//! Windows: monitors from GDI and `QueryDisplayConfig`, brightness through WMI or DDC/CI, the
//! Night Light state from the registry.

mod ddc;
pub(super) mod gamma;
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

use super::{MonitorInfo, NIGHT_LIGHT_STATE_KEY, Probe, normalize_device_path, normalize_wmi_instance, parse_night_light_state};
use crate::sys::{from_wide, wide};
use crate::{Error, Result};

pub use wmi::escape_wql;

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

pub(super) fn display_device_names() -> Vec<String> {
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

pub(super) fn monitors_with(probe: Probe) -> Vec<MonitorInfo> {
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

/// WMI when `supports_wmi`, otherwise DDC/CI (attempted even if it was not probed).
pub(super) fn brightness(monitor: &MonitorInfo) -> Result<u32> {
    if let Some(instance) = monitor.wmi_instance.as_deref().filter(|_| monitor.supports_wmi) {
        return wmi::brightness(instance);
    }
    ddc::brightness(monitor.hmonitor)
}

/// Same back-end choice as [`brightness`]; the level has been checked.
pub(super) fn set_brightness(monitor: &MonitorInfo, level: u32) -> Result<()> {
    if let Some(instance) = monitor.wmi_instance.as_deref().filter(|_| monitor.supports_wmi) {
        return wmi::set_brightness(instance, level);
    }
    ddc::set_brightness(monitor.hmonitor, level)
}

pub(super) fn wmi_brightness_instances() -> Result<Vec<(String, u32)>> {
    wmi::brightness_instances()
}

pub(super) fn night_light_enabled() -> Option<bool> {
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

pub(super) fn open_night_light_settings() -> Result<()> {
    let h = unsafe { ShellExecuteW(None::<HWND>, w!("open"), w!("ms-settings:nightlight"), None, None, SW_SHOWNORMAL) };
    if h.0 as isize > 32 { Ok(()) } else { Err(Error::Win32(windows::core::Error::from_thread())) }
}
