//! Gamma tables through CoreGraphics (`CGGetDisplayTransferByTable`, `CGSetDisplayTransferByTable`).
//!
//! The first tint copies each display's table as it is, usually the calibration from its colour
//! profile. A tint is that table scaled down, so colours stay calibrated underneath, and applying
//! one tint after another never adds up.
//!
//! ## Limits you need to know
//! * macOS puts the calibrated table back by itself when the process ends (however it ends), when
//!   the display's mode or colour profile changes, and after sleep.
//! * What is put back is the table from before the first tint. If the user picks another colour
//!   profile while the tint is on, the old one's calibration is back until macOS sets its own again.
//! * Any other program that sets gamma tables (f.lux, for one) replaces ours, and we replace theirs.
//! * Screenshots and recordings don't show the tint.
//! * Displays without a gamma table (AirPlay, some USB adapters, virtual ones) are
//!   [`Error::Unsupported`].

use std::sync::{Mutex, MutexGuard};

use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayGammaTableCapacity, CGDisplayRestoreColorSyncSettings, CGError,
    CGGetDisplayTransferByTable, CGSetDisplayTransferByTable,
};

use super::{find, screens};
use crate::display::gamma::{GammaRamp, Tint};
use crate::{Error, Result};

/// A display's table: per channel (red, green, blue) the same number of outputs from 0 to 1.
#[derive(Clone, Debug, PartialEq)]
struct Table([Vec<f32>; 3]);

impl Table {
    /// The table with every channel scaled.
    fn scaled(&self, multipliers: [f32; 3]) -> Table {
        let mut table = self.clone();
        for (channel, m) in table.0.iter_mut().zip(multipliers) {
            channel.iter_mut().for_each(|v| *v = (*v * m).clamp(0.0, 1.0));
        }
        table
    }

    /// Equal up to what the hardware's own format may round away.
    fn is_close_to(&self, other: &Table) -> bool {
        const ROUNDING: f32 = 1.0 / 1024.0;
        self.0
            .iter()
            .zip(&other.0)
            .all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() <= ROUNDING))
    }

    /// Resampled to the 256 entries of a [`GammaRamp`].
    fn to_ramp(&self) -> GammaRamp {
        GammaRamp(std::array::from_fn(|c| {
            std::array::from_fn(|i| (sample(&self.0[c], i as f32 / 255.0) * 65535.0).round() as u16)
        }))
    }
}

/// The curve's value at `position` (0..=1), between two entries if need be.
fn sample(curve: &[f32], position: f32) -> f32 {
    let Some(last) = curve.len().checked_sub(1) else { return position };
    let at = position.clamp(0.0, 1.0) * last as f32;
    let below = (at.floor() as usize).min(last);
    let above = (below + 1).min(last);
    let value = curve[below] + (curve[above] - curve[below]) * (at - below as f32);
    if value.is_finite() { value.clamp(0.0, 1.0) } else { position }
}

/// The displays we have tinted, and their own tables.
static CAPTURED: Mutex<Vec<(String, Table)>> = Mutex::new(Vec::new());

fn captured() -> MutexGuard<'static, Vec<(String, Table)>> {
    CAPTURED.lock().unwrap_or_else(|p| p.into_inner())
}

fn read(display: CGDirectDisplayID) -> Result<Table> {
    const NONE: Error = Error::Unsupported("the display has no gamma table");
    let capacity = CGDisplayGammaTableCapacity(display);
    if capacity < 2 {
        return Err(NONE);
    }
    let mut channels: [Vec<f32>; 3] = std::array::from_fn(|_| vec![0.0; capacity as usize]);
    let mut count = 0;
    let [red, green, blue] = &mut channels;
    // SAFETY: each array has `capacity` entries; the call writes at most that many and their
    // number.
    let status = unsafe {
        CGGetDisplayTransferByTable(
            display,
            capacity,
            red.as_mut_ptr(),
            green.as_mut_ptr(),
            blue.as_mut_ptr(),
            &raw mut count,
        )
    };
    if status != CGError::Success || count < 2 {
        return Err(NONE);
    }
    channels.iter_mut().for_each(|c| c.truncate(count as usize));
    Ok(Table(channels))
}

fn write(device: &str, display: CGDirectDisplayID, table: &Table) -> Result<()> {
    let [red, green, blue] = &table.0;
    let size = red.len().min(green.len()).min(blue.len()) as u32;
    // SAFETY: each array has at least `size` entries; the call only reads them.
    let status = unsafe { CGSetDisplayTransferByTable(display, size, red.as_ptr(), green.as_ptr(), blue.as_ptr()) };
    if status == CGError::Success { Ok(()) } else { Err(Error::GammaRejected(device.to_string())) }
}

pub(in crate::display) fn read_ramp(device: &str) -> Result<GammaRamp> {
    read(find(device)?).map(|t| t.to_ramp())
}

pub(in crate::display) fn apply(device: &str, tint: &Tint, allow_dark: bool) -> Result<()> {
    let display = find(device)?;
    let mut captured = captured();
    let own = match captured.iter().position(|(d, _)| d == device) {
        Some(i) => &captured[i].1,
        None => {
            // Also reached for a display that was connected after the first tint.
            let own = read(display)?;
            captured.push((device.to_string(), own));
            &captured[captured.len() - 1].1
        }
    };
    write(device, display, &own.scaled(tint.effective_multipliers(allow_dark)))
}

/// Puts back every table we have replaced, and forgets those that are back. The ramps captured by
/// the portable code are a coarser copy of the same tables, so they aren't needed.
pub(in crate::display) fn restore(_ramps: &[(String, GammaRamp)]) -> Result<()> {
    let mut captured = captured();
    if captured.is_empty() {
        return Ok(());
    }
    // The tables of the colour profiles, on all displays. That is normally what was captured.
    CGDisplayRestoreColorSyncSettings();
    let connected = screens();
    let mut first_err = None;
    captured.retain(|(device, own)| {
        // A display that is gone has lost our table with the connection.
        let Some(screen) = connected.iter().find(|s| s.device == *device) else { return false };
        if read(screen.id).is_ok_and(|now| now.is_close_to(own)) {
            return false;
        }
        match write(device, screen.id, own) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("cannot restore the gamma table of {device}: {e}");
                first_err.get_or_insert(e);
                true
            }
        }
    });
    first_err.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(f: impl Fn(f32) -> f32) -> Table {
        Table(std::array::from_fn(|_| (0..1024).map(|i| f(i as f32 / 1023.0)).collect()))
    }

    #[test]
    fn a_tint_scales_the_displays_own_curve() {
        let own = table(|x| x.powf(1.2) * 0.98);
        let warm = own.scaled([1.0, 0.75, 0.5]);
        assert_eq!(warm.0[0], own.0[0]);
        for i in [0, 100, 512, 1023] {
            assert!((warm.0[1][i] - own.0[1][i] * 0.75).abs() < 1e-6);
            assert!((warm.0[2][i] - own.0[2][i] * 0.5).abs() < 1e-6);
        }
        assert!(!warm.is_close_to(&own));
        assert_eq!(own.scaled([1.0; 3]), own);
        assert!(own.scaled([2.0, 1.5, 1.0]).0.iter().flatten().all(|v| *v <= 1.0));
    }

    #[test]
    fn close_tables() {
        let own = table(|x| x);
        assert!(own.is_close_to(&table(|x| x + 0.0005)));
        assert!(!own.is_close_to(&table(|x| x + 0.01)));
        assert!(!own.is_close_to(&Table([vec![0.0, 1.0], vec![0.0, 1.0], vec![0.0, 1.0]])), "another size");
    }

    #[test]
    fn resampling_to_a_ramp() {
        let ramp = table(|x| x).to_ramp();
        let identity = GammaRamp::identity();
        for (a, b) in ramp.0.iter().flatten().zip(identity.0.iter().flatten()) {
            assert!(a.abs_diff(*b) <= 1, "{a} {b}");
        }
        let coarse = Table(std::array::from_fn(|_| vec![0.0, 0.5, 1.0])).to_ramp();
        assert_eq!((coarse.0[0][0], coarse.0[0][255]), (0, 65535));
        assert!(coarse.0[0].windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(sample(&[], 0.3), 0.3);
        assert_eq!(sample(&[f32::NAN, f32::NAN], 0.3), 0.3);
        assert_eq!(sample(&[0.7], 0.3), 0.7);
    }

    /// Read-only: the table of the first display is complete and rises.
    #[test]
    fn smoke_read_table() {
        let screens = screens();
        let table = read(screens[0].id).expect("a gamma table");
        assert!(table.0.iter().all(|c| c.len() == table.0[0].len() && c.windows(2).all(|w| w[0] <= w[1] + 1e-3)));
        println!(
            "{}: {} entries, top {:?}",
            screens[0].device,
            table.0[0].len(),
            table.0.each_ref().map(|c| c[c.len() - 1])
        );
        assert!(matches!(read(u32::MAX), Err(Error::Unsupported(_))));
    }

    /// Nothing was tinted, so nothing is touched, not even by the system-wide restore.
    #[test]
    fn restoring_without_a_tint_does_nothing() {
        let ramps = [("display-1-0-0-0".to_string(), GammaRamp::identity())];
        assert!(captured().is_empty());
        restore(&ramps).unwrap();
        assert!(captured().is_empty());
    }
}
