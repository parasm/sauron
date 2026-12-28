//! GDI gamma ramps (`GetDeviceGammaRamp` / `SetDeviceGammaRamp`). The ramp is per display device,
//! applied via a DC created with `CreateDCW(NULL, "\\.\DISPLAYn", ...)`.
//!
//! ## Limits you need to know
//! * **Dark ramps are refused.** Since Vista, GDI validates the ramp against a "gamma
//!   range". Measured on Windows 10 22H2 + NVIDIA (`gamma_acceptance_probe` test): a ramp is
//!   accepted iff **every channel's full-scale output is ≥ 50 %** (`ramp[c][255] ≥ 0x8000`);
//!   the DC style and the other entries do not matter. That limit applies to brightness ×
//!   colour multiplier *per channel*, so a warm tint eats into the budget: at 3400 K blue is
//!   already 0.53, so `0.9 @ 3400 K` would be refused. Hence the floor in
//!   [`build_ramp`]. With `allow_dark` the raw ramp is sent
//!   and refused ones come back as `Err(GammaRejected)`. The limit is lifted system-wide by
//!   the registry value `GAMMA_RANGE_REGISTRY_KEY` (`GdiICMGammaRange` = `256`, DWORD,
//!   under `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ICM`), which needs admin and a
//!   log-off; f.lux and Redshift document the same key.
//! * Exclusive-fullscreen D3D games own the output and may override or ignore the ramp.
//! * HDR mode (advanced colour) ignores the GDI gamma ramp entirely.

use windows::Win32::Graphics::Gdi::{CreateDCW, DeleteDC, HDC};
use windows::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};
use windows::core::PCWSTR;

use super::display_device_names;
use crate::display::gamma::{GammaRamp, Tint, build_ramp};
use crate::sys::wide;
use crate::{Error, Result};

struct DisplayDc(HDC);

impl DisplayDc {
    fn open(device: &str) -> Result<Self> {
        let name = wide(device);
        let mut hdc = unsafe { CreateDCW(PCWSTR::null(), PCWSTR(name.as_ptr()), PCWSTR::null(), None) };
        if hdc.is_invalid() {
            hdc = unsafe { CreateDCW(PCWSTR(name.as_ptr()), PCWSTR::null(), PCWSTR::null(), None) };
        }
        if hdc.is_invalid() { Err(Error::Unsupported("cannot open a device context for the display")) } else { Ok(Self(hdc)) }
    }
}

impl Drop for DisplayDc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

pub(in crate::display) fn read_ramp(device: &str) -> Result<GammaRamp> {
    let dc = DisplayDc::open(device)?;
    let mut ramp = GammaRamp([[0u16; 256]; 3]);
    if unsafe { GetDeviceGammaRamp(dc.0, ramp.0.as_mut_ptr() as *mut _) }.as_bool() {
        Ok(ramp)
    } else {
        Err(Error::Unsupported("the display driver does not expose a gamma ramp"))
    }
}

fn write_ramp(device: &str, ramp: &GammaRamp) -> Result<()> {
    let dc = DisplayDc::open(device)?;
    if unsafe { SetDeviceGammaRamp(dc.0, ramp.0.as_ptr() as *const _) }.as_bool() {
        Ok(())
    } else {
        Err(Error::GammaRejected(device.to_string()))
    }
}

pub(in crate::display) fn apply(device: &str, tint: &Tint, allow_dark: bool) -> Result<()> {
    write_ramp(device, &build_ramp(tint, allow_dark))
}

/// Writes the captured ramps back, and identity to displays that appeared later.
pub(in crate::display) fn restore(originals: &[(String, GammaRamp)]) -> Result<()> {
    let mut first_err = None;
    let mut restored = Vec::new();
    for (device, ramp) in originals {
        let result = write_ramp(device, ramp).or_else(|_| write_ramp(device, &GammaRamp::identity()));
        if let Err(e) = result {
            log::warn!("cannot restore the gamma ramp of {device}: {e}");
            first_err.get_or_insert(e);
        }
        restored.push(device.as_str());
    }
    for device in display_device_names() {
        if !restored.contains(&device.as_str())
            && let Err(e) = write_ramp(&device, &GammaRamp::identity())
        {
            first_err.get_or_insert(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::gamma::read_ramp;

    /// Diagnostic: which ramps and DC styles does this driver accept? Each attempt is visible
    /// for ~50 ms and the original ramp is restored after every one. Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored gamma_acceptance_probe --nocapture`
    #[test]
    #[ignore = "briefly changes gamma ramps while probing; run explicitly"]
    fn gamma_acceptance_probe() {
        let devices = display_device_names();
        let device = &devices[0];
        let original = read_ramp(device).unwrap();
        let mut i256 = [[0u16; 256]; 3];
        for ch in &mut i256 {
            for (i, v) in ch.iter_mut().enumerate() {
                *v = (i * 256) as u16;
            }
        }
        let t = |b: f32, k: u32| build_ramp(&Tint { brightness: b, temperature_k: k }, true);
        let cases: Vec<(&str, GammaRamp)> = vec![
            ("original", original.clone()),
            ("identity i*257", GammaRamp::identity()),
            ("i*256", GammaRamp(i256)),
            ("0.95 neutral", t(0.95, 6500)),
            ("0.9 neutral", t(0.9, 6500)),
            ("0.8 neutral", t(0.8, 6500)),
            ("0.7 neutral", t(0.7, 6500)),
            ("0.5 neutral", t(0.5, 6500)),
            ("0.4 neutral", t(0.4, 6500)),
            ("0.2 neutral", t(0.2, 6500)),
            ("1.0 @ 5000K", t(1.0, 5000)),
            ("1.0 @ 3400K", t(1.0, 3400)),
            ("1.0 @ 1900K", t(1.0, 1900)),
            ("0.7 @ 3400K", t(0.7, 3400)),
        ];
        println!("device {device}, original {original:?}, first entries {:?}", &original.0[0][..4]);
        for (name, ramp) in &cases {
            let dc = DisplayDc::open(device).unwrap();
            let ok = unsafe { SetDeviceGammaRamp(dc.0, ramp.0.as_ptr() as *const _) }.as_bool();
            let err = if ok { String::new() } else { windows::core::Error::from_thread().to_string() };
            drop(dc);
            std::thread::sleep(std::time::Duration::from_millis(50));
            let restored = write_ramp(device, &original).is_ok();
            println!("{name:>15}: {} {err} (restored {restored}) first {:?} last {:?}", if ok { "accepted" } else { "REJECTED" }, &ramp.0[0][..3], &ramp.0[0][253..]);
        }
        let name = wide(device);
        let styles: [(&str, PCWSTR, PCWSTR); 3] = [
            ("CreateDC(NULL, dev)", PCWSTR::null(), PCWSTR(name.as_ptr())),
            ("CreateDC(dev, NULL)", PCWSTR(name.as_ptr()), PCWSTR::null()),
            ("CreateDC(DISPLAY, NULL)", windows::core::w!("DISPLAY"), PCWSTR::null()),
        ];
        let ramp = t(0.7, 3400);
        for (label, driver, dev) in styles {
            let hdc = unsafe { CreateDCW(driver, dev, PCWSTR::null(), None) };
            if hdc.is_invalid() {
                println!("{label}: no DC");
                continue;
            }
            let ok = unsafe { SetDeviceGammaRamp(hdc, ramp.0.as_ptr() as *const _) }.as_bool();
            let err = if ok { String::new() } else { windows::core::Error::from_thread().to_string() };
            std::thread::sleep(std::time::Duration::from_millis(50));
            let restored = unsafe { SetDeviceGammaRamp(hdc, original.0.as_ptr() as *const _) }.as_bool();
            unsafe {
                let _ = DeleteDC(hdc);
            }
            println!("{label}: {} {err} (restored {restored})", if ok { "accepted" } else { "REJECTED" });
        }
        assert_eq!(read_ramp(device).unwrap(), original, "probe must leave the ramp as it was");
    }
}
