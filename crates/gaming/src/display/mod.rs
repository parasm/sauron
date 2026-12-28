//! Monitors, hardware brightness, software tint, and the system's own night mode.
//!
//! * [`monitors`] enumerates displays with friendly names and probes how the brightness of each
//!   can be set. **Worker thread**: on Windows the probes take 50–200 ms per monitor.
//! * [`brightness`] / [`set_brightness`] / [`set_all_brightness`] — hardware backlight,
//!   0..=100. **Worker thread.**
//! * [`apply_tint`] / [`reset_tint`] — software dimming + warm tint via gamma ramps; works on
//!   every monitor and is fast enough for the UI thread. See [`Tint`] and [`apply_tint_with`]
//!   for the limits (minimum brightness, resets on mode change / exit).
//! * [`night_light_enabled`] — read-only check of Windows' own Night Light;
//!   [`open_night_light_settings`] opens its Settings page, or that of macOS' Night Shift.
//!
//! ## Hardware brightness
//! | | built-in panel | external monitor |
//! |---|---|---|
//! | Windows | WMI (`supports_wmi`) | DDC/CI (`supports_ddc`) |
//! | macOS | DisplayServices (`supports_wmi`) | Apple displays like the built-in panel; others are [`Error::Unsupported`] |
//!
//! DisplayServices is the private framework behind the brightness keys. It is looked up at run
//! time; should it be missing, every display is `Unsupported`. DDC/CI on a Mac would mean talking
//! to the monitor's I²C bus through private driver interfaces that differ between Apple silicon
//! and Intel and between connectors, so it is left out. [`apply_tint`] dims those monitors.

mod gamma;
#[cfg(target_os = "macos")]
mod mac;
mod percent;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

use crate::{Error, Result};

#[cfg(windows)]
pub use gamma::GAMMA_RANGE_REGISTRY_KEY;
pub use gamma::{
    GammaRamp, MAX_TEMPERATURE_K, MIN_BRIGHTNESS, MIN_TEMPERATURE_K, SAFE_MIN_BRIGHTNESS, Tint, apply_tint,
    apply_tint_with, build_ramp, current_tint, kelvin_to_rgb, original_ramps, original_ramps_captured, read_ramp,
    reset_tint,
};
pub use percent::{percent_to_raw, scale_to_percent};
#[cfg(windows)]
pub use win::escape_wql;

/// One active display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    /// The display's name for this crate, used for gamma ramps; stable for the session.
    /// Windows: the GDI device name, `\\.\DISPLAY1`. macOS: its number and model,
    /// `display-2-10ac-d0e4-1f2e3d`.
    pub id: String,
    /// Friendly name. Windows: from the EDID via `QueryDisplayConfig` ("DELL U2720Q"), falling
    /// back to `EnumDisplayDevices` ("Generic PnP Monitor") and then to `id`. macOS: as in System
    /// Settings ("Built-in Retina Display").
    pub name: String,
    /// `HMONITOR` as `isize`; on macOS the `CGDirectDisplayID`.
    pub hmonitor: isize,
    /// The primary display.
    pub is_primary: bool,
    /// DDC/CI brightness answered when probed (external monitors). Always `false` on macOS.
    pub supports_ddc: bool,
    /// The system itself can set the brightness. Windows: a `WmiMonitorBrightness` instance
    /// matches this display (laptop panels). macOS: DisplayServices controls it (built-in panels
    /// and Apple's external displays).
    pub supports_wmi: bool,
    /// Built-in panel (on Windows according to the connector type: internal / embedded
    /// DisplayPort / UDI).
    pub is_internal: bool,
    /// PnP device interface path (`\\?\DISPLAY#DELA0F1#...#{guid}`), if known. `None` on macOS.
    pub device_path: Option<String>,
    /// The WMI `InstanceName` driving [`brightness`] when `supports_wmi`. `None` on macOS.
    pub wmi_instance: Option<String>,
}

/// Which brightness back-ends [`monitors_with`] should probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Try `GetMonitorBrightness` on each monitor (50–200 ms each; fails fast without DDC/CI).
    /// Ignored on macOS.
    pub ddc: bool,
    /// Ask the system. Windows: query `WmiMonitorBrightness` once (10–50 ms). macOS: ask
    /// DisplayServices about each display (well under a millisecond).
    pub wmi: bool,
}

impl Probe {
    /// Probe both.
    pub const ALL: Probe = Probe { ddc: true, wmi: true };
    /// Probe nothing: enumeration only (~1 ms); `supports_*` are then false.
    pub const NONE: Probe = Probe { ddc: false, wmi: false };
}

/// The [`MonitorInfo::id`]s of all active displays (~0.1 ms), mirrored ones included.
pub fn display_device_names() -> Vec<String> {
    os::display_device_names()
}

/// Windows device paths: `\\?\DISPLAY#LGD0563#4&2b3d4e5f&0&UID265988#{guid}` → `display\lgd0563\4&2b3d4e5f&0&uid265988`.
pub fn normalize_device_path(path: &str) -> String {
    let p = path.trim().trim_start_matches(r"\\?\").trim_start_matches(r"\\.\");
    let p = p.split("#{").next().unwrap_or(p);
    p.replace('#', "\\").to_lowercase()
}

/// WMI instance names: `DISPLAY\LGD0563\4&2b3d4e5f&0&UID265988_0` → `display\lgd0563\4&2b3d4e5f&0&uid265988`.
pub fn normalize_wmi_instance(instance: &str) -> String {
    let s = instance.trim();
    let s = match s.rsplit_once('_') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => s,
    };
    s.to_lowercase()
}

/// Enumerates displays and probes both brightness back-ends. **Worker thread**: on Windows
/// 50–200 ms per external monitor for the DDC/CI probe plus 10–50 ms for WMI; on macOS a few
/// milliseconds, or up to 0.2 s while the main thread is busy.
pub fn monitors() -> Vec<MonitorInfo> {
    monitors_with(Probe::ALL)
}

/// Enumerates displays, probing only the requested back-ends. With [`Probe::NONE`] it is
/// ~1 ms and [`brightness`] will still *try* on demand.
pub fn monitors_with(probe: Probe) -> Vec<MonitorInfo> {
    os::monitors_with(probe)
}

/// Hardware brightness 0..=100. Windows: WMI when `supports_wmi`, otherwise DDC/CI (attempted
/// even if it was not probed). macOS: DisplayServices, `Err(Unsupported)` for monitors it doesn't
/// control. **Worker thread** (50–200 ms for DDC/CI).
pub fn brightness(monitor: &MonitorInfo) -> Result<u32> {
    os::brightness(monitor)
}

/// Sets the hardware brightness (0..=100; `Err(OutOfRange)` above 100 without touching the
/// monitor). Same back-end choice as [`brightness`]. On macOS levels below 6 count as 6 (one step
/// of the brightness keys), because 0 switches the backlight off. A lower level that
/// [`brightness`] has returned for the display is set exactly, so that it can be put back.
/// **Worker thread.**
pub fn set_brightness(monitor: &MonitorInfo, level: u32) -> Result<()> {
    if level > 100 {
        return Err(Error::OutOfRange("brightness must be 0..=100"));
    }
    os::set_brightness(monitor, level)
}

/// [`set_brightness`] on every monitor from [`monitors`]; one `(id, result)` per monitor.
/// **Worker thread** (probing + one DDC/CI write per monitor).
pub fn set_all_brightness(level: u32) -> Vec<(String, Result<()>)> {
    if level > 100 {
        return vec![(String::new(), Err(Error::OutOfRange("brightness must be 0..=100")))];
    }
    monitors().into_iter().map(|m| {
        let r = set_brightness(&m, level);
        (m.id, r)
    }).collect()
}

/// Lists the WMI brightness instances (`InstanceName`, current level) for diagnostics.
/// `Err(Unsupported)` on macOS. **Worker thread.**
pub fn wmi_brightness_instances() -> Result<Vec<(String, u32)>> {
    os::wmi_brightness_instances()
}

/// The CloudStore blob that holds the Night Light on/off state (Windows, relative to `HKCU`).
pub const NIGHT_LIGHT_STATE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";

/// The Settings deep link for Night Light, or for Night Shift on macOS.
pub const NIGHT_LIGHT_SETTINGS_URI: &str = if cfg!(windows) {
    "ms-settings:nightlight"
} else {
    "x-apple.systempreferences:com.apple.Displays-Settings.extension?nightShiftSection"
};

/// Decodes the `Data` blob of [`NIGHT_LIGHT_STATE_KEY`]. Heuristic from the community
/// (there is no public API): the blob is a serialised CloudStore record whose byte 18 is
/// `0x15` while Night Light is **on** and `0x13` while it is **off** (the "on" blob is also
/// two bytes longer: 43 vs 41). Anything else is `None`.
pub fn parse_night_light_state(data: &[u8]) -> Option<bool> {
    match data.get(18)? {
        0x15 => Some(true),
        0x13 => Some(false),
        _ => None,
    }
}

/// Whether Windows' own Night Light is currently on, read from the registry (read-only, ~50 µs).
/// `None` when the value is missing (Night Light never configured, or an unknown layout).
/// Toggling it through the blob is unreliable, so Sauron offers [`open_night_light_settings`]
/// and its own [`apply_tint`] instead.
///
/// Always `None` on macOS: there is no public way to ask whether Night Shift is on.
pub fn night_light_enabled() -> Option<bool> {
    os::night_light_enabled()
}

/// Opens Settings → System → Display → Night light, or System Settings → Displays → Night Shift
/// on macOS ([`NIGHT_LIGHT_SETTINGS_URI`]).
pub fn open_night_light_settings() -> Result<()> {
    os::open_night_light_settings()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How every [`MonitorInfo::id`] starts.
    const DEVICE_PREFIX: &str = if cfg!(windows) { r"\\.\DISPLAY" } else { "display-" };

    fn fake_monitor() -> MonitorInfo {
        MonitorInfo {
            id: r"\\.\DISPLAY9".into(),
            name: "Test".into(),
            hmonitor: 0,
            is_primary: false,
            supports_ddc: false,
            supports_wmi: false,
            is_internal: false,
            device_path: None,
            wmi_instance: None,
        }
    }

    #[test]
    fn brightness_out_of_range_rejected_before_hardware() {
        assert!(matches!(set_brightness(&fake_monitor(), 101), Err(Error::OutOfRange(_))));
        assert!(matches!(set_brightness(&fake_monitor(), u32::MAX), Err(Error::OutOfRange(_))));
        let all = set_all_brightness(101);
        assert_eq!(all.len(), 1);
        assert!(matches!(all[0].1, Err(Error::OutOfRange(_))));
    }

    #[test]
    fn night_light_blob_parsing() {
        let mut on = vec![0u8; 43];
        on[18] = 0x15;
        assert_eq!(parse_night_light_state(&on), Some(true));
        let mut off = vec![0u8; 41];
        off[18] = 0x13;
        assert_eq!(parse_night_light_state(&off), Some(false));
        let mut odd = vec![0u8; 41];
        odd[18] = 0x00;
        assert_eq!(parse_night_light_state(&odd), None);
        assert_eq!(parse_night_light_state(&[0u8; 18]), None);
        assert_eq!(parse_night_light_state(&[]), None);
    }

    #[test]
    fn device_path_and_wmi_instance_normalisation() {
        let path = r"\\?\DISPLAY#LGD0563#4&2b3d4e5f&0&UID265988#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let inst = r"DISPLAY\LGD0563\4&2b3d4e5f&0&UID265988_0";
        assert_eq!(normalize_device_path(path), r"display\lgd0563\4&2b3d4e5f&0&uid265988");
        assert_eq!(normalize_wmi_instance(inst), normalize_device_path(path));
        assert_eq!(normalize_wmi_instance(r"DISPLAY\X\Y_12"), r"display\x\y");
        assert_eq!(normalize_wmi_instance(r"DISPLAY\X\Y_"), r"display\x\y_");
        assert_eq!(normalize_wmi_instance(r"DISPLAY\X\UID_ABC"), r"display\x\uid_abc");
        assert_ne!(normalize_device_path(r"\\?\DISPLAY#DELA0F1#5&1&0&UID4353#{guid}"), normalize_wmi_instance(inst));
    }

    #[test]
    fn probe_constants() {
        assert_eq!(Probe::ALL, Probe { ddc: true, wmi: true });
        assert_eq!(Probe::NONE, Probe { ddc: false, wmi: false });
    }

    /// Read-only smoke: displays enumerate quickly without probes.
    #[test]
    fn smoke_monitors_enumerate_without_probe() {
        let t = std::time::Instant::now();
        let mons = monitors_with(Probe::NONE);
        let elapsed = t.elapsed();
        assert!(!mons.is_empty(), "no monitors");
        assert_eq!(mons.iter().filter(|m| m.is_primary).count(), 1, "exactly one primary");
        assert!(mons.iter().all(|m| m.id.starts_with(DEVICE_PREFIX) && !m.name.is_empty() && m.hmonitor != 0));
        assert!(mons.iter().all(|m| !m.supports_ddc && !m.supports_wmi));
        println!(
            "{} monitor(s) in {:.2} ms: {:?}",
            mons.len(),
            elapsed.as_secs_f64() * 1e3,
            mons.iter().map(|m| (m.id.as_str(), m.is_primary, m.is_internal, m.device_path.is_some())).collect::<Vec<_>>()
        );
    }

    /// Read-only smoke: full probe plus a brightness read per monitor, tolerant of monitors
    /// without DDC/CI or WMI. Prints timings and values only.
    #[test]
    fn smoke_monitors_probe_and_read_brightness() {
        let t = std::time::Instant::now();
        let mons = monitors();
        let probe_ms = t.elapsed().as_secs_f64() * 1e3;
        assert!(!mons.is_empty());
        println!("monitors() with probes: {} monitor(s) in {probe_ms:.1} ms", mons.len());
        for m in &mons {
            let t = std::time::Instant::now();
            let result = brightness(m);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            match &result {
                Ok(level) => {
                    assert!(*level <= 100);
                    assert!(m.supports_ddc || m.supports_wmi, "a readable monitor must have been detected by the probe");
                }
                Err(_) => assert!(!m.supports_ddc && !m.supports_wmi, "probe said supported but read failed"),
            }
            println!("  {} ddc={} wmi={} internal={} brightness={:?} in {ms:.1} ms", m.id, m.supports_ddc, m.supports_wmi, m.is_internal, result.as_ref().map_err(|e| e.to_string()));
        }
    }

    /// Read-only smoke: Night Light state read does not panic.
    #[test]
    fn smoke_night_light_state() {
        let t = std::time::Instant::now();
        let state = night_light_enabled();
        println!("night light: {state:?} in {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
    }
}
