//! Brightness of internal panels through WMI (`root\WMI`: `WmiMonitorBrightness` and
//! `WmiMonitorBrightnessMethods.WmiSetBrightness`), the same path the Settings slider uses.
//! Connecting to WMI takes 10–50 ms, a query a few ms more; **worker thread**. Desktop PCs
//! without an internal panel have no instances (or no class at all): treated as "none".

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VT_UI1, VariantClear, VariantToUInt32};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WBEM_E_INVALID_CLASS, WBEM_E_NOT_FOUND,
    WBEM_E_NOT_SUPPORTED, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
    WbemLocator,
};
use windows::core::{BSTR, PCWSTR};

use crate::sys::{ensure_com, wide};
use crate::{Error, Result};

const NAMESPACE: &str = r"ROOT\WMI";
const BRIGHTNESS_CLASS: &str = "WmiMonitorBrightness";
const METHODS_CLASS: &str = "WmiMonitorBrightnessMethods";

/// `WBEM_E_NOT_SUPPORTED` / `WBEM_E_INVALID_CLASS` / `WBEM_E_NOT_FOUND` mean "this PC has no
/// WMI-controllable panel" (every desktop); everything else is a real WMI failure.
fn wmi_err(e: windows::core::Error) -> Error {
    let code = e.code().0;
    if code == WBEM_E_NOT_SUPPORTED.0 || code == WBEM_E_INVALID_CLASS.0 || code == WBEM_E_NOT_FOUND.0 {
        Error::Unsupported("no WMI brightness control on this PC (no internal panel)")
    } else {
        Error::Wmi(e.to_string())
    }
}

/// Escapes a string for use inside a WQL / object-path string literal.
pub fn escape_wql(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// A VARIANT cleared on drop.
struct Var(VARIANT);

impl Var {
    fn ui1(v: u8) -> Self {
        let mut var = VARIANT::default();
        unsafe {
            let inner = &mut *var.Anonymous.Anonymous;
            inner.vt = VT_UI1;
            inner.Anonymous.bVal = v;
        }
        Self(var)
    }

    fn i4(v: i32) -> Self {
        let mut var = VARIANT::default();
        unsafe {
            let inner = &mut *var.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = v;
        }
        Self(var)
    }

    fn as_u32(&self) -> Option<u32> {
        unsafe { VariantToUInt32(&self.0) }.ok()
    }

    fn as_string(&self) -> Option<String> {
        unsafe {
            let inner = &*self.0.Anonymous.Anonymous;
            (inner.vt == VT_BSTR).then(|| inner.Anonymous.bstrVal.to_string())
        }
    }
}

impl Drop for Var {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

fn get_property(obj: &IWbemClassObject, name: &str) -> Result<Var> {
    let mut var = Var(VARIANT::default());
    let name = wide(name);
    unsafe { obj.Get(PCWSTR(name.as_ptr()), 0, &mut var.0, None, None) }.map_err(wmi_err)?;
    Ok(var)
}

struct Wmi {
    services: IWbemServices,
}

impl Wmi {
    fn connect() -> Result<Self> {
        ensure_com();
        unsafe {
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).map_err(wmi_err)?;
            let services = locator
                .ConnectServer(&BSTR::from(NAMESPACE), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
                .map_err(wmi_err)?;
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
            .map_err(wmi_err)?;
            Ok(Self { services })
        }
    }

    fn query(&self, wql: &str) -> Result<Vec<IWbemClassObject>> {
        let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
        let enumerator: IEnumWbemClassObject =
            unsafe { self.services.ExecQuery(&BSTR::from("WQL"), &BSTR::from(wql), flags, None) }.map_err(wmi_err)?;
        let mut out = Vec::new();
        loop {
            let mut objects: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objects, &mut returned) };
            if hr.is_err() {
                return Err(wmi_err(windows::core::Error::from_hresult(hr)));
            }
            if returned == 0 {
                break;
            }
            if let Some(obj) = objects[0].take() {
                out.push(obj);
            }
        }
        Ok(out)
    }

    fn exec_method(&self, object_path: &str, class: &str, method: &str, params: &[(&str, Var)]) -> Result<()> {
        unsafe {
            let mut class_obj: Option<IWbemClassObject> = None;
            self.services
                .GetObject(&BSTR::from(class), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class_obj), None)
                .map_err(wmi_err)?;
            let class_obj = class_obj.ok_or_else(|| Error::Wmi(format!("class {class} not found")))?;
            let method_w = wide(method);
            let (mut in_sig, mut out_sig) = (None, None);
            class_obj.GetMethod(PCWSTR(method_w.as_ptr()), 0, &mut in_sig, &mut out_sig).map_err(wmi_err)?;
            let in_sig = in_sig.ok_or_else(|| Error::Wmi(format!("{method} has no input parameters")))?;
            let in_params = in_sig.SpawnInstance(0).map_err(wmi_err)?;
            for (name, value) in params {
                let name_w = wide(name);
                in_params.Put(PCWSTR(name_w.as_ptr()), 0, &value.0, 0).map_err(wmi_err)?;
            }
            self.services
                .ExecMethod(&BSTR::from(object_path), &BSTR::from(method), WBEM_GENERIC_FLAG_TYPE(0), None, &in_params, None, None)
                .map_err(wmi_err)?;
        }
        Ok(())
    }
}

/// `(InstanceName, CurrentBrightness)` of every WMI-controllable panel; empty on desktops.
pub(crate) fn brightness_instances() -> Result<Vec<(String, u32)>> {
    let wmi = Wmi::connect()?;
    let objects = wmi.query(&format!("SELECT InstanceName, CurrentBrightness FROM {BRIGHTNESS_CLASS}"))?;
    let mut out = Vec::with_capacity(objects.len());
    for obj in &objects {
        let name = get_property(obj, "InstanceName")?.as_string().unwrap_or_default();
        let level = get_property(obj, "CurrentBrightness")?.as_u32().unwrap_or(0);
        out.push((name, level));
    }
    Ok(out)
}

/// Current brightness (0..=100) of the panel with this `InstanceName`.
pub(crate) fn brightness(instance: &str) -> Result<u32> {
    let wmi = Wmi::connect()?;
    let wql = format!("SELECT CurrentBrightness FROM {BRIGHTNESS_CLASS} WHERE InstanceName=\"{}\"", escape_wql(instance));
    let objects = wmi.query(&wql)?;
    let obj = objects.first().ok_or(Error::Unsupported("the panel is no longer reported by WMI"))?;
    get_property(obj, "CurrentBrightness")?.as_u32().ok_or(Error::Wmi("CurrentBrightness is not numeric".into()))
}

/// `WmiSetBrightness(Timeout = 0, Brightness = level)` on the panel with this `InstanceName`.
pub(crate) fn set_brightness(instance: &str, level: u32) -> Result<()> {
    let level = u8::try_from(level.min(100)).unwrap_or(100);
    let wmi = Wmi::connect()?;
    let path = format!("{METHODS_CLASS}.InstanceName=\"{}\"", escape_wql(instance));
    wmi.exec_method(&path, METHODS_CLASS, "WmiSetBrightness", &[("Timeout", Var::i4(0)), ("Brightness", Var::ui1(level))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wql_escaping() {
        assert_eq!(escape_wql(r"DISPLAY\LGD0563\4&2b3d4e5f&0&UID265988_0"), r"DISPLAY\\LGD0563\\4&2b3d4e5f&0&UID265988_0");
        assert_eq!(escape_wql(r#"a"b"#), r#"a\"b"#);
        assert_eq!(escape_wql("plain"), "plain");
    }

    #[test]
    fn variants_round_trip() {
        assert_eq!(Var::ui1(42).as_u32(), Some(42));
        assert_eq!(Var::i4(7).as_u32(), Some(7));
        assert_eq!(Var::i4(7).as_string(), None);
        assert_eq!(Var(VARIANT::default()).as_string(), None);
    }

    /// Read-only smoke: the WMI brightness query either lists panels or fails cleanly.
    #[test]
    fn smoke_wmi_brightness_query() {
        let t = std::time::Instant::now();
        let result = brightness_instances();
        let elapsed = t.elapsed();
        match &result {
            Ok(list) => {
                for (_, level) in list {
                    assert!(*level <= 100);
                }
                println!("WMI: {} brightness-capable panel(s) in {:.1} ms", list.len(), elapsed.as_secs_f64() * 1e3);
            }
            Err(e) => println!("WMI brightness unavailable ({e}) after {:.1} ms", elapsed.as_secs_f64() * 1e3),
        }
    }
}
