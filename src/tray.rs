//! System-tray (menu bar on macOS) icon and menu.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app::Signal;
use crate::platform::wording::per_os;

pub struct Tray {
    _icon: TrayIcon,
    autostart: CheckMenuItem,
    taskbar: CheckMenuItem,
}

impl Tray {
    /// Keeps the menu checkmarks in sync with settings changed elsewhere.
    pub fn sync(&self, launch_at_login: bool, show_in_taskbar: bool) {
        self.autostart.set_checked(launch_at_login);
        self.taskbar.set_checked(show_in_taskbar);
    }
}

pub fn create(tx: Sender<Signal>, ctx: egui::Context, launch_at_login: bool, show_in_taskbar: bool) -> Option<Tray> {
    let menu = Menu::new();
    let summon = MenuItem::with_id("summon", "Summon the Eye", true, None);
    let settings = MenuItem::with_id("settings", "Settings…", true, None);
    let autostart = CheckMenuItem::with_id("autostart", "Launch at login", true, launch_at_login, None);
    let taskbar = CheckMenuItem::with_id("taskbar", per_os!(win: "Show in taskbar", mac: "Show in Dock"), true, show_in_taskbar, None);
    let config = MenuItem::with_id("config", "Open config file", true, None);
    let reload = MenuItem::with_id("reload", "Reload config", true, None);
    let folder = MenuItem::with_id("folder", "Open data folder", true, None);
    let quit = MenuItem::with_id("quit", "Quit Sauron", true, None);
    let (sep1, sep2, sep3) = (PredefinedMenuItem::separator(), PredefinedMenuItem::separator(), PredefinedMenuItem::separator());
    if let Err(e) = menu.append_items(&[
        &summon, &settings, &sep1, &autostart, &taskbar, &sep2, &config, &reload, &folder, &sep3, &quit,
    ]) {
        log::warn!("tray menu: {e}");
    }

    {
        let tx = tx.clone();
        let ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let sig = match e.id.0.as_str() {
                "summon" => Signal::Summon,
                "settings" => Signal::OpenSettings,
                "autostart" => Signal::ToggleAutostart,
                "taskbar" => Signal::ToggleTaskbar,
                "config" => Signal::OpenConfig,
                "reload" => Signal::Reload,
                "folder" => Signal::OpenFolder,
                "quit" => Signal::Quit,
                _ => return,
            };
            let _ = tx.send(sig);
            ctx.request_repaint();
        })));
    }
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        // Menu bar icons open their menu on any click; the Eye is its first item.
        if cfg!(target_os = "macos") {
            return;
        }
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            let _ = tx.send(Signal::Summon);
            ctx.request_repaint();
        }
    }));

    let builder = per_os!(
        win: TrayIconBuilder::new().with_icon(Icon::from_rgba(eye_icon_rgba(32), 32, 32).ok()?),
        mac: TrayIconBuilder::new().with_icon_templated(Icon::from_rgba(menu_bar_icon_rgba(44), 44, 44).ok()?),
    );
    match builder
        .with_menu(Box::new(menu))
        .with_tooltip("Sauron: the Eye is watching")
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .build()
    {
        Ok(icon) => Some(Tray { _icon: icon, autostart, taskbar }),
        Err(e) => {
            log::warn!("could not create tray icon: {e}");
            None
        }
    }
}

/// A tiny anti-aliased version of the Eye for the tray and window icon.
pub fn eye_icon_rgba(size: u32) -> Vec<u8> {
    let core = [0xd6, 0xe4, 0xf0];
    let mid = [0x4f, 0x75, 0x94];
    let base = [0x2c, 0x3e, 0x50];
    let pupil = [0x05, 0x08, 0x0b];
    let ss = 4; // supersampling
    let mut out = vec![0u8; (size * size * 4) as usize];
    let half = size as f32 / 2.0;
    let (a, b) = (half * 0.96, half * 0.58);
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let px = x as f32 + (sx as f32 + 0.5) / ss as f32 - half;
                    let py = y as f32 + (sy as f32 + 0.5) / ss as f32 - half;
                    let lid = b * (1.0 - (px / a).powi(2));
                    if px.abs() > a || py.abs() > lid {
                        continue;
                    }
                    let d = (px * px + py * py).sqrt() / b;
                    let mix = |c0: [u8; 3], c1: [u8; 3], t: f32| -> [f32; 3] {
                        let t = t.clamp(0.0, 1.0);
                        [0, 1, 2].map(|i| c0[i] as f32 + (c1[i] as f32 - c0[i] as f32) * t)
                    };
                    let mut col = if d < 0.45 { mix(core, mid, d / 0.45) } else { mix(mid, base, (d - 0.45) / 0.55) };
                    let slit_w = half * 0.10 * (1.0 - (py / (b * 0.95)).powi(2)).max(0.0);
                    if px.abs() < slit_w {
                        col = pupil.map(|v| v as f32);
                    }
                    acc[0] += col[0];
                    acc[1] += col[1];
                    acc[2] += col[2];
                    acc[3] += 1.0;
                }
            }
            let i = ((y * size + x) * 4) as usize;
            if acc[3] > 0.0 {
                out[i] = (acc[0] / acc[3]) as u8;
                out[i + 1] = (acc[1] / acc[3]) as u8;
                out[i + 2] = (acc[2] / acc[3]) as u8;
                out[i + 3] = (acc[3] / (ss * ss) as f32 * 255.0) as u8;
            }
        }
    }
    out
}

/// The Eye as a menu bar template image: only its alpha counts, macOS picks the colour to
/// suit the menu bar. An outlined lid, a solid iris and a slit for the pupil.
#[cfg(target_os = "macos")]
fn menu_bar_icon_rgba(size: u32) -> Vec<u8> {
    const SS: u32 = 4; // supersampling
    let half = size as f32 / 2.0;
    let (a, b) = (half * 0.92, half * 0.62);
    let stroke = size as f32 * 0.075;
    let inked = |px: f32, py: f32| {
        // Distance to the lid, measured vertically and corrected for its slope.
        let lid = b * (1.0 - (px / a).powi(2));
        let slope = 2.0 * b * px / (a * a);
        let inside = (lid - py.abs()) / (1.0 + slope * slope).sqrt();
        if px.abs() > a || inside < 0.0 {
            return false;
        }
        let r = (px * px + py * py).sqrt();
        let iris = b * 0.66;
        let slit = iris * 0.26 * (1.0 - (py / (iris * 0.92)).powi(2)).max(0.0);
        inside < stroke || (r < iris && px.abs() > slit)
    };
    let mut out = vec![0u8; (size * size * 4) as usize];
    for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size, i as u32 / size);
        let hits = (0..SS * SS)
            .filter(|s| {
                let at = |p: u32, s: u32| p as f32 + (s as f32 + 0.5) / SS as f32 - half;
                inked(at(x, s % SS), at(y, s / SS))
            })
            .count();
        pixel[3] = (hits as f32 / (SS * SS) as f32 * 255.0).round() as u8;
    }
    out
}

/// The macOS app icon: the Eye on a dark rounded square, on Apple's icon grid.
#[cfg(target_os = "macos")]
fn app_icon_rgba(size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let s = size as f32;
    // The grid for a 1024 px icon: an 824 px square with 185 px corners.
    let (margin, radius) = (s * 100.0 / 1024.0, s * 185.0 / 1024.0);
    let half = s / 2.0;
    let extent = half - margin;
    let eye_size = ((s * 0.66).round() as u32).max(1);
    let eye = eye_icon_rgba(eye_size);
    let eye_at = (size as i64 - i64::from(eye_size)) / 2;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size, i as u32 / size);
        let hits = (0..SS * SS)
            .filter(|k| {
                let at = |p: u32, k: u32| (p as f32 + (k as f32 + 0.5) / SS as f32 - half).abs();
                let (px, py) = (at(x, k % SS), at(y, k / SS));
                let (dx, dy) = ((px - (extent - radius)).max(0.0), (py - (extent - radius)).max(0.0));
                px <= extent && py <= extent && (dx * dx + dy * dy).sqrt() <= radius
            })
            .count();
        if hits == 0 {
            continue;
        }
        // A dark tower sky, with the Eye's cold glow behind it.
        let t = y as f32 / s;
        let (gx, gy) = ((x as f32 - half) / (half * 0.95), (y as f32 - half) / (half * 0.6));
        let glow = (1.0 - (gx * gx + gy * gy).sqrt()).max(0.0).powi(2);
        let mut c = [
            26.0 - 16.0 * t + 40.0 * glow,
            35.0 - 21.0 * t + 62.0 * glow,
            46.0 - 27.0 * t + 80.0 * glow,
        ];
        let (ex, ey) = (i64::from(x) - eye_at, i64::from(y) - eye_at);
        if (0..i64::from(eye_size)).contains(&ex) && (0..i64::from(eye_size)).contains(&ey) {
            let e = &eye[((ey as u32 * eye_size + ex as u32) * 4) as usize..][..4];
            let alpha = f32::from(e[3]) / 255.0;
            for (c, e) in c.iter_mut().zip(e) {
                *c += (f32::from(*e) - *c) * alpha;
            }
        }
        for (out, c) in pixel.iter_mut().zip(c) {
            *out = c.clamp(0.0, 255.0) as u8;
        }
        pixel[3] = (hits as f32 / (SS * SS) as f32 * 255.0).round() as u8;
    }
    out
}

/// The macOS counterpart of [`write_ico`]: a folder of PNGs for `iconutil`, which makes the
/// bundle's icon from it (see scripts/package.sh).
#[cfg(target_os = "macos")]
pub fn write_iconset(dir: &std::path::Path) -> std::io::Result<()> {
    use image::ImageEncoder;
    std::fs::create_dir_all(dir)?;
    for points in [16u32, 32, 128, 256, 512] {
        for scale in [1, 2] {
            let px = points * scale;
            let suffix = if scale == 2 { "@2x" } else { "" };
            let file = std::fs::File::create(dir.join(format!("icon_{points}x{points}{suffix}.png")))?;
            image::codecs::png::PngEncoder::new(std::io::BufWriter::new(file))
                .write_image(&app_icon_rgba(px), px, px, image::ExtendedColorType::Rgba8)
                .map_err(std::io::Error::other)?;
        }
    }
    Ok(())
}

/// The multi-size Windows icon (.ico) of the Eye that build.rs embeds into the exe:
/// `cargo run -- --write-icon assets\sauron.ico`. Small sizes are plain 32-bit bitmaps
/// (what every Explorer/taskbar code path reads), the 256 px image is PNG-compressed.
pub fn write_ico(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(path, ico_bytes()?)
}

fn ico_bytes() -> std::io::Result<Vec<u8>> {
    use image::ImageEncoder;
    const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
    let mut images = Vec::with_capacity(SIZES.len());
    for size in SIZES {
        let rgba = eye_icon_rgba(size);
        let data = if size >= 256 {
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&rgba, size, size, image::ExtendedColorType::Rgba8)
                .map_err(std::io::Error::other)?;
            png
        } else {
            dib_entry(&rgba, size)
        };
        images.push((size, data));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, data) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]); // width, height, palette colours, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        out.extend_from_slice(data);
    }
    Ok(out)
}

/// A 32-bit BGRA device-independent bitmap icon entry: bottom-up rows, then the 1-bit mask
/// (all opaque; transparency comes from the alpha channel).
fn dib_entry(rgba: &[u8], size: u32) -> Vec<u8> {
    let (w, h) = (size as usize, size as usize);
    let mask_stride = w.div_ceil(32) * 4;
    let mut out = Vec::with_capacity(40 + w * h * 4 + mask_stride * h);
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER size
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&((h * 2) as i32).to_le_bytes()); // colour + mask planes
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((w * h * 4 + mask_stride * h) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // resolution and palette fields: unused
    for y in (0..h).rev() {
        for x in 0..w {
            let i = (y * w + x) * 4;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    out.resize(out.len() + mask_stride * h, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_directory_is_consistent() {
        let ico = ico_bytes().unwrap();
        assert_eq!(&ico[..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        assert_eq!(count, 7);
        let mut expected_offset = 6 + 16 * count;
        for i in 0..count {
            let e = &ico[6 + 16 * i..6 + 16 * (i + 1)];
            let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            assert_eq!(offset, expected_offset);
            expected_offset += size;
        }
        assert_eq!(expected_offset, ico.len());
        // The 256 px entry is a PNG, the others are bitmaps with a 40-byte header.
        assert_eq!(&ico[ico.len() - u32::from_le_bytes(ico[6 + 16 * 6 + 8..6 + 16 * 6 + 12].try_into().unwrap()) as usize..][..4], b"\x89PNG");
        assert_eq!(ico[6 + 16 * count], 40);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn mac_icons_are_symmetric_and_open_at_the_corners() {
        for (px, size) in [(menu_bar_icon_rgba(44), 44usize), (app_icon_rgba(128), 128)] {
            assert_eq!(px.len(), size * size * 4);
            let alpha = |x: usize, y: usize| px[(y * size + x) * 4 + 3];
            assert_eq!(alpha(0, 0), 0);
            assert_eq!(alpha(size - 1, size - 1), 0);
            for y in 0..size {
                for x in 0..size {
                    assert_eq!(alpha(x, y), alpha(size - 1 - x, y), "{x},{y} of {size}");
                }
            }
        }
        let bar = menu_bar_icon_rgba(44);
        let alpha = |x: usize, y: usize| bar[(y * 44 + x) * 4 + 3];
        assert_eq!(alpha(22, 22), 0, "the pupil is see-through");
        assert_eq!(alpha(28, 22), 255, "the iris is solid");
    }

    #[test]
    fn icon_is_centred_and_transparent_at_the_corners() {
        let px = eye_icon_rgba(32);
        assert_eq!(px[3], 0, "corner is transparent");
        let centre = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(px[centre + 3], 255, "centre is opaque");
    }
}
