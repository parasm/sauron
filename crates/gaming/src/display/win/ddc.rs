//! DDC/CI brightness for external monitors via the dxva2 "physical monitor" API. Every call
//! is an I²C round trip to the monitor: 50–200 ms, sometimes more, and monitors or
//! adapters without DDC/CI support simply fail. **Worker thread.**

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::HMONITOR;

use crate::display::percent::{percent_to_raw, scale_to_percent};
use crate::{Error, Result};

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
