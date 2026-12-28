//! macOS: displays from CoreGraphics, brightness through DisplayServices, gamma tables, and the
//! way to the Night Shift settings.

pub(super) mod gamma;
mod services;

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayIsActive, CGDisplayIsBuiltin, CGDisplayIsInMirrorSet, CGDisplayModelNumber,
    CGDisplaySerialNumber, CGDisplayVendorNumber, CGError, CGGetOnlineDisplayList, CGMainDisplayID,
};
use objc2_foundation::{NSString, NSURL};

use super::{MonitorInfo, NIGHT_LIGHT_SETTINGS_URI, Probe};
use crate::{Error, Result};

/// A display that shows a picture.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Screen {
    id: CGDirectDisplayID,
    /// [`MonitorInfo::id`].
    device: String,
}

/// The displays that show a picture, in the system's order (the main display first). Unlike the
/// list of *active* displays this includes those that mirror another one: they have a backlight
/// and a gamma table of their own.
fn screens() -> Vec<Screen> {
    const MAX: usize = 32;
    let mut ids = [0; MAX];
    let mut count = 0;
    // SAFETY: the array has MAX entries; the call writes at most that many and their number.
    let status = unsafe { CGGetOnlineDisplayList(MAX as u32, ids.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        return Vec::new();
    }
    ids[..(count as usize).min(MAX)]
        .iter()
        .filter(|&&id| CGDisplayIsActive(id) || CGDisplayIsInMirrorSet(id))
        .map(|&id| Screen { id, device: device_name(id) })
        .collect()
}

/// The number alone is only unique among the displays connected right now, so the name also says
/// which model it is. What was captured from one display is then never applied to another.
fn device_name(id: CGDirectDisplayID) -> String {
    let (vendor, model) = (CGDisplayVendorNumber(id), CGDisplayModelNumber(id));
    format!("display-{id}-{vendor:x}-{model:x}-{:x}", CGDisplaySerialNumber(id))
}

/// The display with this [`MonitorInfo::id`], if it is still connected.
fn find(device: &str) -> Result<CGDirectDisplayID> {
    let found = screens().into_iter().find(|s| s.device == device);
    found.map(|s| s.id).ok_or(Error::Unsupported("the display is no longer connected"))
}

pub(super) fn display_device_names() -> Vec<String> {
    screens().into_iter().map(|s| s.device).collect()
}

pub(super) fn monitors_with(probe: Probe) -> Vec<MonitorInfo> {
    let named = sauron_mac::display::list();
    let main = CGMainDisplayID();
    screens()
        .into_iter()
        .enumerate()
        .map(|(index, Screen { id, device })| {
            let is_internal = CGDisplayIsBuiltin(id);
            // A display that mirrors another one is not in the other list.
            let name = named.iter().find(|d| d.id == id).map(|d| d.name.clone()).filter(|n| !n.is_empty());
            let name = name.unwrap_or_else(|| {
                if is_internal { "Built-in Display".to_string() } else { format!("Display {}", index + 1) }
            });
            MonitorInfo {
                id: device,
                name,
                hmonitor: id as isize,
                is_primary: id == main,
                supports_ddc: false,
                supports_wmi: probe.wmi && services::can_change(id),
                is_internal,
                device_path: None,
                wmi_instance: None,
            }
        })
        .collect()
}

pub(super) fn brightness(monitor: &MonitorInfo) -> Result<u32> {
    services::brightness(find(&monitor.id)?)
}

/// The level has been checked.
pub(super) fn set_brightness(monitor: &MonitorInfo, level: u32) -> Result<()> {
    services::set_brightness(find(&monitor.id)?, level)
}

pub(super) fn wmi_brightness_instances() -> Result<Vec<(String, u32)>> {
    Err(Error::Unsupported("WMI only exists on Windows"))
}

pub(super) fn night_light_enabled() -> Option<bool> {
    None
}

pub(super) fn open_night_light_settings() -> Result<()> {
    let opened = autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(NIGHT_LIGHT_SETTINGS_URI))?;
        Some(NSWorkspace::sharedWorkspace().openURL(&url))
    });
    if opened == Some(true) { Ok(()) } else { Err(Error::Unsupported("System Settings could not be opened")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_link_is_a_valid_url_for_system_settings() {
        let url = NSURL::URLWithString(&NSString::from_str(NIGHT_LIGHT_SETTINGS_URI)).expect("a valid URL");
        assert_eq!(url.scheme().unwrap().to_string(), "x-apple.systempreferences");
        assert_eq!(url.absoluteString().unwrap().to_string(), NIGHT_LIGHT_SETTINGS_URI, "nothing was escaped or lost");
    }

    #[test]
    fn a_display_is_found_by_its_full_name_only() {
        let screens = screens();
        for s in &screens {
            assert_eq!(find(&s.device).unwrap(), s.id);
            assert!(matches!(find(&format!("{}0", s.device)), Err(Error::Unsupported(_))), "another model");
        }
        assert!(matches!(find("display-4294967295-0-0-0"), Err(Error::Unsupported(_))));
        assert!(matches!(find(""), Err(Error::Unsupported(_))));
    }

    #[test]
    fn a_disconnected_monitor_has_no_brightness() {
        let mut gone = monitors_with(Probe::NONE).remove(0);
        gone.id = "display-4294967295-0-0-0".to_string();
        assert!(matches!(brightness(&gone), Err(Error::Unsupported(_))));
        assert!(matches!(set_brightness(&gone, 50), Err(Error::Unsupported(_))), "refused before anything is set");
    }
}
