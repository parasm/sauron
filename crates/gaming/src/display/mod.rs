//! Monitors, hardware brightness, software tint and Night Light.
//!
//! * [`monitors`] enumerates displays with friendly names and probes which brightness
//!   path each supports (WMI for laptop panels, DDC/CI for external monitors).
//!   **Worker thread**: the probes take 50–200 ms per monitor.
//! * [`brightness`] / [`set_brightness`] / [`set_all_brightness`] — hardware backlight,
//!   0..=100. **Worker thread.**
//! * [`apply_tint`] / [`reset_tint`] — software dimming + warm tint via gamma ramps; works on
//!   every monitor and is fast enough for the UI thread. See [`gamma`](self) docs on
//!   `Tint` for the limits (minimum brightness, resets on mode change / exit).
//! * [`night_light_enabled`] — read-only check of Windows' own Night Light;
//!   [`open_night_light_settings`] opens its Settings page.

mod ddc;
mod gamma;
mod wmi;

use core::ffi::c_void;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY, SW_SHOWNORMAL};
use windows::core::{BOOL, PCWSTR, w};

use crate::sys::{from_wide, wide};
use crate::{Error, Result};

pub use ddc::{percent_to_raw, scale_to_percent};
pub use gamma::{
    GAMMA_RANGE_REGISTRY_KEY, GammaRamp, MAX_TEMPERATURE_K, MIN_BRIGHTNESS, MIN_TEMPERATURE_K, SAFE_MIN_BRIGHTNESS, Tint,
    apply_tint, apply_tint_with, build_ramp, current_tint, kelvin_to_rgb, original_ramps, original_ramps_captured, read_ramp,
    reset_tint,
};
pub use wmi::escape_wql;

/// One active display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    /// GDI device name, `\\.\DISPLAY1`; stable for the session, used for gamma ramps.
    pub id: String,
    /// Friendly name from the EDID via `QueryDisplayConfig` ("DELL U2720Q"), falling back to
    /// `EnumDisplayDevices` ("Generic PnP Monitor") and then to `id`.
    pub name: String,
    /// `HMONITOR` as `isize`.
    pub hmonitor: isize,
    /// The primary display.
    pub is_primary: bool,
    /// DDC/CI brightness answered when probed (external monitors).
    pub supports_ddc: bool,
    /// A `WmiMonitorBrightness` instance matches this display (laptop panels).
    pub supports_wmi: bool,
    /// Built-in panel according to the connector type (internal / embedded DisplayPort / UDI).
    pub is_internal: bool,
    /// PnP device interface path (`\\?\DISPLAY#DELA0F1#...#{guid}`), if known.
    pub device_path: Option<String>,
    /// The WMI `InstanceName` driving [`brightness`] when `supports_wmi`.
    pub wmi_instance: Option<String>,
}

/// Which brightness back-ends [`monitors_with`] should probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Try `GetMonitorBrightness` on each monitor (50–200 ms each; fails fast without DDC/CI).
    pub ddc: bool,
    /// Query `WmiMonitorBrightness` once (10–50 ms).
    pub wmi: bool,
}

impl Probe {
    /// Probe both.
    pub const ALL: Probe = Probe { ddc: true, wmi: true };
    /// Probe nothing: enumeration only (~1 ms); `supports_*` are then false.
    pub const NONE: Probe = Probe { ddc: false, wmi: false };
}

struct GdiMonitor {
    hmonitor: isize,
    device: String,
    primary: bool,
}

extern "system" fn monitor_enum_proc(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the `&mut Vec<GdiMonitor>` passed by `gdi_monitors`.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<GdiMonitor>) };
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmon, (&mut mi as *mut MONITORINFOEXW).cast::<MONITORINFO>()) }.as_bool() {
        out.push(GdiMonitor {
            hmonitor: hmon.0 as isize,
            device: from_wide(&mi.szDevice),
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    BOOL::from(true)
}

fn gdi_monitors() -> Vec<GdiMonitor> {
    let mut out: Vec<GdiMonitor> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(monitor_enum_proc), LPARAM(&mut out as *mut Vec<GdiMonitor> as isize)) };
    out
}

/// GDI device names (`\\.\DISPLAY1`, …) of all active displays, ~0.1 ms.
pub fn display_device_names() -> Vec<String> {
    gdi_monitors().into_iter().map(|m| m.device).collect()
}

struct Target {
    gdi_name: String,
    friendly: String,
    device_path: String,
    internal: bool,
}

fn display_config_targets() -> Vec<Target> {
    let mut targets = Vec::new();
    let (mut paths, mut modes): (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>);
    let mut attempts = 0;
    loop {
        let (mut np, mut nm) = (0u32, 0u32);
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != ERROR_SUCCESS {
            return targets;
        }
        paths = (0..np).map(|_| DISPLAYCONFIG_PATH_INFO::default()).collect();
        modes = (0..nm).map(|_| DISPLAYCONFIG_MODE_INFO::default()).collect();
        let err = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
        if err == ERROR_SUCCESS {
            paths.truncate(np as usize);
            break;
        }
        attempts += 1;
        if err != ERROR_INSUFFICIENT_BUFFER || attempts > 3 {
            return targets;
        }
    }
    for path in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0 {
            continue;
        }
        let tech = target.outputTechnology;
        targets.push(Target {
            gdi_name: from_wide(&source.viewGdiDeviceName),
            friendly: from_wide(&target.monitorFriendlyDeviceName),
            device_path: from_wide(&target.monitorDevicePath),
            internal: tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
        });
    }
    targets
}

/// `EnumDisplayDevices(adapter, 0)`: the first monitor on the adapter → (description, interface path).
fn enum_display_device(adapter: &str) -> Option<(String, String)> {
    let name = wide(adapter);
    let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    unsafe { EnumDisplayDevicesW(PCWSTR(name.as_ptr()), 0, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME) }
        .as_bool()
        .then(|| (from_wide(&dd.DeviceString), from_wide(&dd.DeviceID)))
}

/// `\\?\DISPLAY#LGD0563#4&2b3d4e5f&0&UID265988#{guid}` → `display\lgd0563\4&2b3d4e5f&0&uid265988`.
pub fn normalize_device_path(path: &str) -> String {
    let p = path.trim().trim_start_matches(r"\\?\").trim_start_matches(r"\\.\");
    let p = p.split("#{").next().unwrap_or(p);
    p.replace('#', "\\").to_lowercase()
}

/// `DISPLAY\LGD0563\4&2b3d4e5f&0&UID265988_0` → `display\lgd0563\4&2b3d4e5f&0&uid265988`.
pub fn normalize_wmi_instance(instance: &str) -> String {
    let s = instance.trim();
    let s = match s.rsplit_once('_') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => s,
    };
    s.to_lowercase()
}

/// Enumerates displays and probes both brightness back-ends. **Worker thread**:
/// 50–200 ms per external monitor for the DDC/CI probe plus 10–50 ms for WMI.
pub fn monitors() -> Vec<MonitorInfo> {
    monitors_with(Probe::ALL)
}

/// Enumerates displays, probing only the requested back-ends. With [`Probe::NONE`] it is
/// ~1 ms and [`brightness`] will still *try* DDC/CI on demand.
pub fn monitors_with(probe: Probe) -> Vec<MonitorInfo> {
    let gdi = gdi_monitors();
    let targets = display_config_targets();
    let wmi_instances: Vec<String> = if probe.wmi {
        match wmi::brightness_instances() {
            Ok(list) => list.into_iter().map(|(name, _)| name).collect(),
            Err(e) => {
                log::debug!("WMI brightness unavailable: {e}");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let mut out = Vec::with_capacity(gdi.len());
    for g in gdi {
        let target = targets.iter().find(|t| t.gdi_name.eq_ignore_ascii_case(&g.device));
        let fallback = enum_display_device(&g.device);
        let (mut name, device_path, is_internal) = match target {
            Some(t) => (t.friendly.clone(), Some(t.device_path.clone()), t.internal),
            None => (String::new(), fallback.as_ref().map(|(_, path)| path.clone()), false),
        };
        if name.trim().is_empty() {
            name = fallback.as_ref().map(|(desc, _)| desc.clone()).unwrap_or_default();
        }
        if name.trim().is_empty() {
            name = g.device.clone();
        }
        let device_path = device_path.filter(|p| !p.is_empty());
        let wmi_instance = device_path
            .as_deref()
            .map(normalize_device_path)
            .and_then(|norm| wmi_instances.iter().find(|i| normalize_wmi_instance(i) == norm).cloned())
            .or_else(|| (is_internal && wmi_instances.len() == 1).then(|| wmi_instances[0].clone()));
        let supports_wmi = wmi_instance.is_some();
        let supports_ddc = probe.ddc && !supports_wmi && ddc::brightness(g.hmonitor).is_ok();
        out.push(MonitorInfo {
            id: g.device,
            name,
            hmonitor: g.hmonitor,
            is_primary: g.primary,
            supports_ddc,
            supports_wmi,
            is_internal,
            device_path,
            wmi_instance,
        });
    }
    out
}

/// Hardware brightness 0..=100: WMI when `supports_wmi`, otherwise DDC/CI (attempted even if
/// it was not probed). **Worker thread** (50–200 ms for DDC/CI).
pub fn brightness(monitor: &MonitorInfo) -> Result<u32> {
    if let Some(instance) = monitor.wmi_instance.as_deref().filter(|_| monitor.supports_wmi) {
        return wmi::brightness(instance);
    }
    ddc::brightness(monitor.hmonitor)
}

/// Sets the hardware brightness (0..=100; `Err(OutOfRange)` above 100 without touching the
/// monitor). Same back-end choice as [`brightness`]. **Worker thread.**
pub fn set_brightness(monitor: &MonitorInfo, level: u32) -> Result<()> {
    if level > 100 {
        return Err(Error::OutOfRange("brightness must be 0..=100"));
    }
    if let Some(instance) = monitor.wmi_instance.as_deref().filter(|_| monitor.supports_wmi) {
        return wmi::set_brightness(instance, level);
    }
    ddc::set_brightness(monitor.hmonitor, level)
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
/// **Worker thread.**
pub fn wmi_brightness_instances() -> Result<Vec<(String, u32)>> {
    wmi::brightness_instances()
}

/// The CloudStore blob that holds the Night Light on/off state (relative to `HKCU`).
pub const NIGHT_LIGHT_STATE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";

/// The Settings deep link for Night Light.
pub const NIGHT_LIGHT_SETTINGS_URI: &str = "ms-settings:nightlight";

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
pub fn night_light_enabled() -> Option<bool> {
    let key = wide(NIGHT_LIGHT_STATE_KEY);
    let mut buf = [0u8; 4096];
    let mut size = buf.len() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            w!("Data"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    parse_night_light_state(&buf[..size as usize])
}

/// Opens Settings → System → Display → Night light (`ms-settings:nightlight`).
pub fn open_night_light_settings() -> Result<()> {
    let h = unsafe { ShellExecuteW(None::<HWND>, w!("open"), w!("ms-settings:nightlight"), None, None, SW_SHOWNORMAL) };
    if h.0 as isize > 32 { Ok(()) } else { Err(Error::Win32(windows::core::Error::from_thread())) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(mons.iter().all(|m| m.id.starts_with(r"\\.\DISPLAY") && !m.name.is_empty() && m.hmonitor != 0));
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
