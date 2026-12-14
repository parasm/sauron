//! Software dimming and night tint through the GDI gamma ramp (`SetDeviceGammaRamp`), which
//! works on every monitor, internal or external, with or without DDC/CI.
//!
//! The first [`apply_tint`] captures each display's current ramp (the user's calibration)
//! into a global `OnceLock`; [`reset_tint`] puts those back. The ramp is per display
//! device, applied via a DC created with `CreateDCW(NULL, "\\.\DISPLAYn", ...)`.
//!
//! ## Limits you need to know
//! * **Dark ramps are refused.** Since Vista, GDI validates the ramp against a "gamma
//!   range". Measured on Windows 10 22H2 + NVIDIA (`gamma_acceptance_probe` test): a ramp is
//!   accepted iff **every channel's full-scale output is ≥ 50 %** (`ramp[c][255] ≥ 0x8000`);
//!   the DC style and the other entries do not matter. That limit applies to brightness ×
//!   colour multiplier *per channel*, so a warm tint eats into the budget: at 3400 K blue is
//!   already 0.53, so `0.9 @ 3400 K` would be refused. Unless the caller passes `allow_dark`
//!   to [`apply_tint_with`], [`build_ramp`] therefore floors each channel at
//!   [`SAFE_MIN_BRIGHTNESS`] (0.5): the result is the dimmest/warmest ramp the driver
//!   accepts ([`Tint::effective_multipliers`] tells the UI what was really applied, and
//!   [`Tint::is_limited`] whether anything was lost). With `allow_dark` the raw ramp is sent
//!   and refused ones come back as `Err(GammaRejected)`. The limit is lifted system-wide by
//!   the registry value [`GAMMA_RANGE_REGISTRY_KEY`] (`GdiICMGammaRange` = `256`, DWORD,
//!   under `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ICM`), which needs admin and a
//!   log-off; f.lux and Redshift document the same key.
//! * **The ramp is not permanent.** Windows reverts to the default ramp when the display
//!   mode changes (resolution, a fullscreen game toggling exclusive mode, monitor
//!   hot-plug, log-off) and when the process that set it exits. Re-apply
//!   [`current_tint`] after such events, and call [`reset_tint`] on exit so the captured
//!   calibration is restored rather than the identity ramp.
//! * Exclusive-fullscreen D3D games own the output and may override or ignore the ramp.
//! * HDR mode (advanced colour) ignores the GDI gamma ramp entirely.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Gdi::{CreateDCW, DeleteDC, HDC};
use windows::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};
use windows::core::PCWSTR;

use crate::sys::wide;
use crate::{Error, Result};

/// The registry value that lifts the gamma-range limit (admin, takes effect after log-off).
pub const GAMMA_RANGE_REGISTRY_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ICM\GdiICMGammaRange = 256 (DWORD)";

/// Lowest brightness this crate will ever produce (with `allow_dark`).
pub const MIN_BRIGHTNESS: f32 = 0.2;
/// Lowest per-channel output (brightness × colour multiplier) without `allow_dark`: the
/// default Windows gamma range refuses anything below 50 % at full scale (measured).
pub const SAFE_MIN_BRIGHTNESS: f32 = 0.5;
/// Warmest colour temperature (candle light).
pub const MIN_TEMPERATURE_K: u32 = 1900;
/// Neutral colour temperature: multipliers (1, 1, 1).
pub const MAX_TEMPERATURE_K: u32 = 6500;

/// A GDI gamma ramp: 256 entries of 0..=65535 for red, green and blue.
#[derive(Clone, PartialEq, Eq)]
pub struct GammaRamp(pub [[u16; 256]; 3]);

impl GammaRamp {
    /// The linear ramp (`i * 257`).
    pub fn identity() -> Self {
        let mut ramp = [[0u16; 256]; 3];
        for channel in &mut ramp {
            for (i, v) in channel.iter_mut().enumerate() {
                *v = (i * 257) as u16;
            }
        }
        Self(ramp)
    }

    /// True if every channel is non-decreasing (what `SetDeviceGammaRamp` requires).
    pub fn is_monotonic(&self) -> bool {
        self.0.iter().all(|ch| ch.windows(2).all(|w| w[0] <= w[1]))
    }

    /// The last (full-scale) value of each channel, as a fraction of 65535.
    pub fn peak(&self) -> [f32; 3] {
        [self.0[0][255], self.0[1][255], self.0[2][255]].map(|v| v as f32 / 65535.0)
    }
}

impl Default for GammaRamp {
    fn default() -> Self {
        Self::identity()
    }
}

impl std::fmt::Debug for GammaRamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let p = self.peak();
        write!(f, "GammaRamp(peak r={:.3} g={:.3} b={:.3})", p[0], p[1], p[2])
    }
}

/// Software brightness and colour temperature.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tint {
    /// 0.2..=1.0; effective per-channel values below [`SAFE_MIN_BRIGHTNESS`] need `allow_dark`.
    pub brightness: f32,
    /// 1900..=6500 K; 6500 is neutral.
    pub temperature_k: u32,
}

impl Tint {
    /// Full brightness, neutral colour: the identity ramp.
    pub const NEUTRAL: Tint = Tint { brightness: 1.0, temperature_k: MAX_TEMPERATURE_K };

    /// Clamps to the supported ranges (brightness ≥ [`MIN_BRIGHTNESS`], or
    /// ≥ [`SAFE_MIN_BRIGHTNESS`] unless `allow_dark`; NaN becomes 1.0).
    pub fn clamped(self, allow_dark: bool) -> Tint {
        let min = if allow_dark { MIN_BRIGHTNESS } else { SAFE_MIN_BRIGHTNESS };
        let brightness = if self.brightness.is_nan() { 1.0 } else { self.brightness.clamp(min, 1.0) };
        Tint { brightness, temperature_k: self.temperature_k.clamp(MIN_TEMPERATURE_K, MAX_TEMPERATURE_K) }
    }

    /// True when applying this tint would produce the identity ramp.
    pub fn is_neutral(&self) -> bool {
        self.brightness >= 1.0 && self.temperature_k >= MAX_TEMPERATURE_K
    }

    /// The per-channel full-scale multipliers (`brightness × kelvin_to_rgb`) that
    /// [`build_ramp`] will actually use: floored at [`SAFE_MIN_BRIGHTNESS`] unless `allow_dark`.
    pub fn effective_multipliers(&self, allow_dark: bool) -> [f32; 3] {
        let t = self.clamped(allow_dark);
        let floor = if allow_dark { 0.0 } else { SAFE_MIN_BRIGHTNESS };
        kelvin_to_rgb(t.temperature_k).map(|m| (t.brightness * m).max(floor).min(1.0))
    }

    /// True if the default gamma range forces a less dim / less warm ramp than requested
    /// (i.e. some channel was floored); the UI can suggest [`GAMMA_RANGE_REGISTRY_KEY`].
    pub fn is_limited(&self) -> bool {
        let t = self.clamped(true);
        kelvin_to_rgb(t.temperature_k).iter().any(|m| t.brightness * m < SAFE_MIN_BRIGHTNESS - 1e-6)
    }
}

impl Default for Tint {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// Tanner Helland's black-body approximation, un-normalised, in 0..=1.
fn helland_rgb(kelvin: f64) -> [f64; 3] {
    let t = kelvin / 100.0;
    let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
    let g = if t <= 66.0 {
        99.470_802_586_1 * t.ln() - 161.119_568_166_1
    } else {
        288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
    };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
    };
    [r, g, b].map(|v| (v / 255.0).clamp(0.0, 1.0))
}

/// RGB multipliers (0..=1) for a colour temperature, normalised so that
/// [`MAX_TEMPERATURE_K`] is exactly `(1, 1, 1)`; input is clamped to 1900..=6500.
/// Uses Tanner Helland's approximation of the black-body curve.
pub fn kelvin_to_rgb(kelvin: u32) -> [f32; 3] {
    let k = f64::from(kelvin.clamp(MIN_TEMPERATURE_K, MAX_TEMPERATURE_K));
    let raw = helland_rgb(k);
    let white = helland_rgb(f64::from(MAX_TEMPERATURE_K));
    let mut out = [0.0f32; 3];
    for (o, (r, w)) in out.iter_mut().zip(raw.into_iter().zip(white)) {
        *o = (r / w).clamp(0.0, 1.0) as f32;
    }
    out
}

/// Builds the linear ramp for a tint: `value = input × brightness × channel multiplier`,
/// using [`Tint::effective_multipliers`] (per-channel floor at [`SAFE_MIN_BRIGHTNESS`]
/// unless `allow_dark`). Always monotonic.
pub fn build_ramp(tint: &Tint, allow_dark: bool) -> GammaRamp {
    let mult = tint.effective_multipliers(allow_dark);
    let mut ramp = [[0u16; 256]; 3];
    for (channel, m) in ramp.iter_mut().zip(mult) {
        let scale = m * 65535.0 / 255.0;
        for (i, v) in channel.iter_mut().enumerate() {
            *v = (i as f32 * scale).round().clamp(0.0, 65535.0) as u16;
        }
    }
    GammaRamp(ramp)
}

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

/// Reads the current gamma ramp of a display device (`\\.\DISPLAY1`, see
/// [`super::MonitorInfo::id`]).
pub fn read_ramp(device: &str) -> Result<GammaRamp> {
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

static ORIGINAL: OnceLock<Vec<(String, GammaRamp)>> = OnceLock::new();
static CURRENT: Mutex<Option<Tint>> = Mutex::new(None);

fn current_lock() -> std::sync::MutexGuard<'static, Option<Tint>> {
    CURRENT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Applies a tint to every display, flooring each channel at [`SAFE_MIN_BRIGHTNESS`] so the
/// default gamma range accepts it (see [`Tint::is_limited`]). The first call captures the
/// original ramps for [`reset_tint`]. ~2 ms per display; fine on the UI thread.
pub fn apply_tint(tint: &Tint) -> Result<()> {
    apply_tint_with(tint, false)
}

/// Like [`apply_tint`], but `allow_dark` sends the raw ramp (brightness down to
/// [`MIN_BRIGHTNESS`], any temperature); expect `Err(GammaRejected)` from drivers that
/// enforce the default gamma range unless [`GAMMA_RANGE_REGISTRY_KEY`] is set. Displays that
/// reject the ramp are reported after the others have been tinted.
pub fn apply_tint_with(tint: &Tint, allow_dark: bool) -> Result<()> {
    let devices = super::display_device_names();
    if devices.is_empty() {
        return Err(Error::Unsupported("no display devices"));
    }
    ORIGINAL.get_or_init(|| {
        devices
            .iter()
            .filter_map(|d| match read_ramp(d) {
                Ok(r) => Some((d.clone(), r)),
                Err(e) => {
                    log::warn!("cannot read the gamma ramp of {d}: {e}");
                    None
                }
            })
            .collect()
    });
    let tint = tint.clamped(allow_dark);
    let ramp = build_ramp(&tint, allow_dark);
    let mut first_err = None;
    let mut applied = 0;
    for d in &devices {
        match write_ramp(d, &ramp) {
            Ok(()) => applied += 1,
            Err(e) => {
                log::warn!("gamma ramp rejected on {d}: {e}");
                first_err.get_or_insert(e);
            }
        }
    }
    if applied > 0 {
        *current_lock() = Some(tint);
    }
    first_err.map_or(Ok(()), Err)
}

/// Restores the ramps captured by the first [`apply_tint`] (identity for displays that
/// appeared later). No-op if nothing was ever applied. Call this before exiting.
pub fn reset_tint() -> Result<()> {
    let Some(originals) = ORIGINAL.get() else {
        *current_lock() = None;
        return Ok(());
    };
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
    for device in super::display_device_names() {
        if !restored.contains(&device.as_str())
            && let Err(e) = write_ramp(&device, &GammaRamp::identity())
        {
            first_err.get_or_insert(e);
        }
    }
    *current_lock() = None;
    first_err.map_or(Ok(()), Err)
}

/// The tint last applied by this process, `None` after [`reset_tint`] (or never applied).
pub fn current_tint() -> Option<Tint> {
    *current_lock()
}

/// True once [`apply_tint`] has captured the original ramps.
pub fn original_ramps_captured() -> bool {
    ORIGINAL.get().is_some()
}

/// The ramps captured by the first [`apply_tint`], per display device.
pub fn original_ramps() -> Option<&'static [(String, GammaRamp)]> {
    ORIGINAL.get().map(Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn kelvin_6500_is_neutral() {
        let rgb = kelvin_to_rgb(6500);
        for c in rgb {
            assert!(close(c, 1.0, 1e-6), "{rgb:?}");
        }
        assert_eq!(kelvin_to_rgb(10_000), rgb, "clamped to 6500");
    }

    #[test]
    fn kelvin_3400_is_warm() {
        let [r, g, b] = kelvin_to_rgb(3400);
        assert!(close(r, 1.0, 1e-6));
        assert!((0.6..0.9).contains(&g), "g={g}");
        assert!((0.4..0.7).contains(&b), "b={b}");
        assert!(r > g && g > b);
    }

    #[test]
    fn kelvin_1900_is_very_warm_and_monotonic() {
        let [r, g, b] = kelvin_to_rgb(1900);
        assert!(close(r, 1.0, 1e-6));
        assert!(b < 0.2, "b={b}");
        assert!(g < 0.6, "g={g}");
        assert_eq!(kelvin_to_rgb(1000), kelvin_to_rgb(1900), "clamped to 1900");
        let mut prev = kelvin_to_rgb(1900);
        for k in (2000..=6500).step_by(100) {
            let cur = kelvin_to_rgb(k);
            assert!(cur[2] >= prev[2] - 1e-6 && cur[1] >= prev[1] - 1e-6, "cooler must not be less blue/green at {k} K");
            assert!(cur.iter().all(|v| (0.0..=1.0).contains(v)));
            prev = cur;
        }
    }

    #[test]
    fn identity_ramp() {
        let id = GammaRamp::identity();
        assert_eq!(id.0[0][0], 0);
        assert_eq!(id.0[1][255], 65535);
        assert_eq!(id.0[2][128], 128 * 257);
        assert!(id.is_monotonic());
        assert_eq!(id.peak(), [1.0, 1.0, 1.0]);
        assert_eq!(GammaRamp::default(), id);
        assert_eq!(build_ramp(&Tint::NEUTRAL, false), id, "neutral tint is the identity ramp");
        assert!(Tint::NEUTRAL.is_neutral());
        assert!(!Tint { brightness: 0.9, temperature_k: 6500 }.is_neutral());
        assert!(!Tint { brightness: 1.0, temperature_k: 6000 }.is_neutral());
    }

    #[test]
    fn ramps_are_monotonic_and_clamped() {
        for (b, k) in [(1.0, 6500), (0.7, 3400), (0.4, 1900), (0.2, 2700), (0.55, 5000), (1.0, 1900)] {
            let ramp = build_ramp(&Tint { brightness: b, temperature_k: k }, true);
            assert!(ramp.is_monotonic(), "{b} {k}");
            assert!(ramp.0.iter().all(|ch| ch[0] == 0), "input 0 stays black");
            let peak = ramp.peak();
            assert!(close(peak[0], b, 1e-3), "red peak {} vs {b}", peak[0]);
            let mult = kelvin_to_rgb(k);
            for c in 0..3 {
                assert!(close(peak[c], b * mult[c], 1e-3), "channel {c}: {} vs {}", peak[c], b * mult[c]);
            }
        }
    }

    #[test]
    fn brightness_clamp() {
        let too_dark = Tint { brightness: 0.1, temperature_k: 6500 };
        assert!(close(build_ramp(&too_dark, false).peak()[0], SAFE_MIN_BRIGHTNESS, 1e-3));
        assert!(close(build_ramp(&too_dark, true).peak()[0], MIN_BRIGHTNESS, 1e-3));
        let too_bright = Tint { brightness: 1.7, temperature_k: 6500 };
        assert_eq!(build_ramp(&too_bright, false), GammaRamp::identity());
        assert_eq!(too_dark.clamped(false), Tint { brightness: SAFE_MIN_BRIGHTNESS, temperature_k: 6500 });
        assert_eq!(too_dark.clamped(true), Tint { brightness: MIN_BRIGHTNESS, temperature_k: 6500 });
        assert_eq!(Tint { brightness: f32::NAN, temperature_k: 100 }.clamped(false), Tint { brightness: 1.0, temperature_k: 1900 });
        assert_eq!(Tint { brightness: 0.5, temperature_k: 9000 }.clamped(false).temperature_k, 6500);
    }

    /// The default gamma range refuses any channel below 50 % at full scale (measured), so
    /// without `allow_dark` every channel is floored there and the ramp is always accepted.
    #[test]
    fn per_channel_floor_without_allow_dark() {
        let warm_dim = Tint { brightness: 0.7, temperature_k: 3400 };
        let safe = warm_dim.effective_multipliers(false);
        let raw = warm_dim.effective_multipliers(true);
        assert!(close(safe[0], 0.7, 1e-6) && close(raw[0], 0.7, 1e-6), "red is untouched");
        assert!(safe[1] > SAFE_MIN_BRIGHTNESS && close(safe[1], raw[1], 1e-6), "green is above the floor");
        assert!(close(safe[2], SAFE_MIN_BRIGHTNESS, 1e-6), "blue is floored: {safe:?}");
        assert!(raw[2] < SAFE_MIN_BRIGHTNESS, "raw blue is below the floor: {raw:?}");
        assert!(warm_dim.is_limited());
        assert!(!Tint { brightness: 1.0, temperature_k: 3400 }.is_limited(), "blue at 3400 K is 0.53");
        assert!(Tint { brightness: 1.0, temperature_k: 1900 }.is_limited());
        assert!(!Tint { brightness: 0.5, temperature_k: 6500 }.is_limited());
        assert!(Tint { brightness: 0.49, temperature_k: 6500 }.is_limited());
        assert!(!Tint::NEUTRAL.is_limited());
        for (b, k) in [(0.2, 1900), (0.5, 3400), (1.0, 1900), (0.6, 2700), (1.0, 6500)] {
            let ramp = build_ramp(&Tint { brightness: b, temperature_k: k }, false);
            assert!(ramp.is_monotonic());
            assert!(ramp.0.iter().all(|ch| ch[255] >= 0x8000), "{b} @ {k} K would be refused: {ramp:?}");
        }
        let safe_ramp = build_ramp(&warm_dim, false);
        assert!(close(safe_ramp.peak()[2], 0.5, 1e-3));
        assert!(build_ramp(&warm_dim, true).peak()[2] < 0.4);
    }

    /// Read-only smoke: the current ramp of the first display is readable.
    #[test]
    fn smoke_read_current_ramp() {
        let devices = super::super::display_device_names();
        assert!(!devices.is_empty(), "no display devices");
        let t = std::time::Instant::now();
        let ramp = read_ramp(&devices[0]).expect("GetDeviceGammaRamp");
        let elapsed = t.elapsed();
        assert_eq!(ramp.0[0].len(), 256);
        println!("{} display device(s); ramp of the first read in {:.2} ms: {ramp:?}, monotonic: {}", devices.len(), elapsed.as_secs_f64() * 1e3, ramp.is_monotonic());
        assert!(!original_ramps_captured(), "nothing applied yet");
        assert_eq!(current_tint(), None);
        assert!(original_ramps().is_none());
        assert!(reset_tint().is_ok(), "reset without apply is a no-op");
    }

    /// Diagnostic: which ramps and DC styles does this driver accept? Each attempt is visible
    /// for ~50 ms and the original ramp is restored after every one. Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored gamma_acceptance_probe --nocapture`
    #[test]
    #[ignore = "briefly changes gamma ramps while probing; run explicitly"]
    fn gamma_acceptance_probe() {
        let devices = super::super::display_device_names();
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

    /// Visibly tints every display warm and dimmer for 300 ms, then restores the captured
    /// ramps. Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored tint_apply_and_reset --nocapture`
    #[test]
    #[ignore = "changes the gamma ramp of every display for 300 ms; run explicitly"]
    fn tint_apply_and_reset() {
        let devices = super::super::display_device_names();
        let before: Vec<GammaRamp> = devices.iter().map(|d| read_ramp(d).unwrap()).collect();
        let tint = Tint { brightness: 0.7, temperature_k: 3400 };
        let t = std::time::Instant::now();
        let applied = apply_tint(&tint);
        println!("apply_tint on {} display(s) took {:.2} ms: {applied:?}", devices.len(), t.elapsed().as_secs_f64() * 1e3);
        let check = std::panic::catch_unwind(|| {
            applied.as_ref().expect("apply_tint");
            assert!(original_ramps_captured());
            assert_eq!(current_tint(), Some(tint));
            assert_eq!(original_ramps().unwrap().len(), devices.len());
            let now = read_ramp(&devices[0]).unwrap();
            let expected = tint.effective_multipliers(false);
            println!("applied ramp {now:?}, expected multipliers {expected:?}, limited by the gamma range: {}", tint.is_limited());
            for (got, want) in now.peak().into_iter().zip(expected) {
                assert!(close(got, want, 0.01), "ramp did not take: {now:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        let reset = reset_tint();
        println!("reset_tint: {reset:?}");
        reset.expect("reset_tint");
        assert_eq!(current_tint(), None);
        for (d, original) in devices.iter().zip(&before) {
            assert_eq!(&read_ramp(d).unwrap(), original, "ramp of {d} not restored");
        }
        if let Err(p) = check {
            std::panic::resume_unwind(p);
        }
    }
}
