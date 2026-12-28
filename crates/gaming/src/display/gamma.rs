//! Software dimming and night tint through the display's gamma ramp, which works on every monitor,
//! internal or external, whether or not its brightness can be set.
//!
//! The first [`apply_tint`] captures each display's current ramp (the user's calibration);
//! [`reset_tint`] puts those back. What to send is worked out here; `win/gamma.rs`
//! (`SetDeviceGammaRamp`) and `mac/gamma.rs` (`CGSetDisplayTransferByTable`) read and write the
//! ramps, and document what limits there are:
//!
//! * **Windows refuses dark ramps.** Without `allow_dark`, [`build_ramp`] floors each channel at
//!   [`SAFE_MIN_BRIGHTNESS`] (0.5): the result is the dimmest/warmest ramp the driver accepts
//!   ([`Tint::effective_multipliers`] tells the UI what was really applied, and
//!   [`Tint::is_limited`] whether anything was lost). macOS accepts any ramp, so nothing is
//!   floored there and `allow_dark` makes no difference; only [`MIN_BRIGHTNESS`] holds, to keep
//!   the screen readable.
//! * **The ramp is not permanent.** Both systems go back to their own when the display mode
//!   changes (resolution, a fullscreen game, monitor hot-plug, sleep) and when the process that
//!   set it exits. Re-apply [`current_tint`] after such events, and call [`reset_tint`] on exit so
//!   that the captured calibration is restored.

use std::sync::{Mutex, OnceLock};

use super::os::gamma as os;
use crate::{Error, Result};

/// The registry value that lifts the gamma-range limit (admin, takes effect after log-off).
#[cfg(windows)]
pub const GAMMA_RANGE_REGISTRY_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ICM\GdiICMGammaRange = 256 (DWORD)";

/// Lowest brightness this crate will ever produce (with `allow_dark`).
pub const MIN_BRIGHTNESS: f32 = 0.2;
/// Lowest brightness without `allow_dark`. Windows: also the lowest per-channel output
/// (brightness × colour multiplier), because the default gamma range refuses anything below
/// 50 % at full scale (measured). macOS has no such limit, so it is [`MIN_BRIGHTNESS`].
pub const SAFE_MIN_BRIGHTNESS: f32 = if cfg!(windows) { 0.5 } else { MIN_BRIGHTNESS };
/// What every channel must reach at full scale for the system to take the ramp.
const CHANNEL_FLOOR: f32 = if cfg!(windows) { SAFE_MIN_BRIGHTNESS } else { 0.0 };
/// Warmest colour temperature (candle light).
pub const MIN_TEMPERATURE_K: u32 = 1900;
/// Neutral colour temperature: multipliers (1, 1, 1).
pub const MAX_TEMPERATURE_K: u32 = 6500;

/// A gamma ramp: 256 entries of 0..=65535 for red, green and blue.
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
    /// [`build_ramp`] will actually use: on Windows floored at [`SAFE_MIN_BRIGHTNESS`] unless
    /// `allow_dark`.
    pub fn effective_multipliers(&self, allow_dark: bool) -> [f32; 3] {
        let t = self.clamped(allow_dark);
        let floor = if allow_dark { 0.0 } else { CHANNEL_FLOOR };
        kelvin_to_rgb(t.temperature_k).map(|m| (t.brightness * m).max(floor).min(1.0))
    }

    /// True if Windows' default gamma range forces a less dim / less warm ramp than requested
    /// (i.e. some channel was floored); the UI can suggest `GAMMA_RANGE_REGISTRY_KEY`. Never true
    /// on macOS.
    pub fn is_limited(&self) -> bool {
        let t = self.clamped(true);
        kelvin_to_rgb(t.temperature_k).iter().any(|m| t.brightness * m < CHANNEL_FLOOR - 1e-6)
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
/// using [`Tint::effective_multipliers`] (on Windows with a per-channel floor at
/// [`SAFE_MIN_BRIGHTNESS`] unless `allow_dark`). Always monotonic. On macOS the display's own
/// curve takes the place of `input`, so its calibration stays in effect under the tint.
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

/// Reads the current gamma ramp of a display device ([`super::MonitorInfo::id`]). On macOS the
/// display's table may be finer; this is every nth point of it.
pub fn read_ramp(device: &str) -> Result<GammaRamp> {
    os::read_ramp(device)
}

static ORIGINAL: OnceLock<Vec<(String, GammaRamp)>> = OnceLock::new();
static CURRENT: Mutex<Option<Tint>> = Mutex::new(None);

fn current_lock() -> std::sync::MutexGuard<'static, Option<Tint>> {
    CURRENT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Applies a tint to every display. On Windows each channel is floored at
/// [`SAFE_MIN_BRIGHTNESS`] so the default gamma range accepts it (see [`Tint::is_limited`]). The
/// first call captures the original ramps for [`reset_tint`]. ~2 ms per display; fine on the UI
/// thread. Applying the same tint again changes nothing, so it can be repeated to survive
/// display-mode changes.
pub fn apply_tint(tint: &Tint) -> Result<()> {
    apply_tint_with(tint, false)
}

/// Like [`apply_tint`], but `allow_dark` sends the raw ramp (brightness down to
/// [`MIN_BRIGHTNESS`], any temperature); on Windows expect `Err(GammaRejected)` from drivers that
/// enforce the default gamma range unless `GAMMA_RANGE_REGISTRY_KEY` is set. On macOS both
/// functions do the same. Displays that reject the ramp are reported after the others have been
/// tinted.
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
    let mut first_err = None;
    let mut applied = 0;
    for d in &devices {
        match os::apply(d, &tint, allow_dark) {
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

/// Restores the ramps from before the tint. On Windows those captured by the first
/// [`apply_tint`], and identity for displays that appeared later; on macOS each display's own,
/// whenever it appeared. No-op if nothing was ever applied. Call this before exiting.
pub fn reset_tint() -> Result<()> {
    let Some(originals) = ORIGINAL.get() else {
        *current_lock() = None;
        return Ok(());
    };
    let result = os::restore(originals);
    *current_lock() = None;
    result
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
    #[cfg(windows)]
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

    /// macOS takes any ramp, so nothing is floored and nothing is lost.
    #[cfg(target_os = "macos")]
    #[test]
    fn no_floor_on_macos() {
        for (b, k) in [(0.2, 1900), (0.5, 3400), (1.0, 1900), (0.6, 2700)] {
            let tint = Tint { brightness: b, temperature_k: k };
            assert_eq!(tint.effective_multipliers(false), tint.effective_multipliers(true));
            assert_eq!(build_ramp(&tint, false), build_ramp(&tint, true));
            assert!(!tint.is_limited());
        }
        let darkest = Tint { brightness: 0.0, temperature_k: 6500 }.effective_multipliers(true);
        assert!(darkest.iter().all(|m| close(*m, MIN_BRIGHTNESS, 1e-6)), "still readable: {darkest:?}");
    }

    /// Read-only smoke: the current ramp of the first display is readable.
    #[test]
    fn smoke_read_current_ramp() {
        let devices = super::super::display_device_names();
        assert!(!devices.is_empty(), "no display devices");
        let t = std::time::Instant::now();
        let ramp = read_ramp(&devices[0]).expect("the gamma ramp");
        let elapsed = t.elapsed();
        assert_eq!(ramp.0[0].len(), 256);
        println!("{} display device(s); ramp of the first read in {:.2} ms: {ramp:?}, monotonic: {}", devices.len(), elapsed.as_secs_f64() * 1e3, ramp.is_monotonic());
        assert!(!original_ramps_captured(), "nothing applied yet");
        assert_eq!(current_tint(), None);
        assert!(original_ramps().is_none());
        assert!(reset_tint().is_ok(), "reset without apply is a no-op");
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
            let now = read_ramp(d).unwrap();
            let off_by = now.0.iter().flatten().zip(original.0.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            // macOS keeps the table in its own format, which may round.
            let rounding = if cfg!(windows) { 0 } else { 64 };
            assert!(off_by <= rounding, "ramp of {d} not restored: off by {off_by}");
        }
        if let Err(p) = check {
            std::panic::resume_unwind(p);
        }
    }
}
