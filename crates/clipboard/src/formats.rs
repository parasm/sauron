//! Pure encoders/decoders for the binary clipboard formats we handle:
//! `CF_DIB` / `CF_DIBV5` bitmaps, `CF_HDROP` (`DROPFILES`) file lists and `CF_UNICODETEXT`.

use std::path::PathBuf;

use crate::imaging::{MAX_PIXELS, Rgba};

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const LCS_SRGB: u32 = 0x7352_4742; // 'sRGB'
const LCS_GM_IMAGES: u32 = 4;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    u32_at(b, at).map(|v| v as i32)
}

/// Scales the bits selected by `mask` to 0..=255.
fn channel(v: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let val = (v & mask) >> shift;
    if bits >= 8 {
        (val >> (bits - 8)) as u8
    } else {
        let max = (1u32 << bits) - 1;
        ((val * 255 + max / 2) / max) as u8
    }
}

/// Decodes a packed DIB (`BITMAPINFOHEADER`/V4/V5 + colour table + pixels), as found in
/// `CF_DIB` and `CF_DIBV5`, into straight RGBA. Supports 1/4/8-bit palettes and 16/24/32-bit
/// `BI_RGB`/`BI_BITFIELDS`. 32-bit data whose alpha bytes are all zero is treated as opaque.
pub(crate) fn parse_dib(data: &[u8]) -> Option<Rgba> {
    let header_size = u32_at(data, 0)? as usize;
    if header_size < 40 || header_size > data.len() {
        return None;
    }
    let width = i32_at(data, 4)?;
    let height = i32_at(data, 8)?;
    let bit_count = u16_at(data, 14)?;
    let compression = u32_at(data, 16)?;
    let clr_used = u32_at(data, 32)? as usize;
    if width <= 0 || height == 0 || height == i32::MIN {
        return None;
    }
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    if w.checked_mul(h)? > MAX_PIXELS {
        return None;
    }
    let top_down = height < 0;

    let mut offset = header_size;
    let (mut masks, mut has_alpha_mask) = ([0u32; 4], false);
    match compression {
        BI_BITFIELDS | BI_ALPHABITFIELDS => {
            if header_size >= 52 {
                masks = [u32_at(data, 40)?, u32_at(data, 44)?, u32_at(data, 48)?, 0];
                if header_size >= 56 {
                    masks[3] = u32_at(data, 52)?;
                }
            } else {
                // BITMAPINFOHEADER: the masks follow the header.
                let n = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
                for (i, m) in masks.iter_mut().take(n).enumerate() {
                    *m = u32_at(data, header_size + i * 4)?;
                }
                offset += n * 4;
            }
            has_alpha_mask = masks[3] != 0;
            if bit_count != 16 && bit_count != 32 {
                return None;
            }
        }
        BI_RGB => {
            masks = match bit_count {
                16 => [0x7C00, 0x03E0, 0x001F, 0],
                _ => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0],
            };
        }
        _ => return None, // RLE, JPEG, PNG-in-DIB: not seen on the clipboard in practice.
    }

    let palette: Vec<[u8; 4]> = if bit_count <= 8 {
        if !matches!(bit_count, 1 | 4 | 8) {
            return None;
        }
        let n = if clr_used == 0 { 1usize << bit_count } else { clr_used.min(1 << bit_count) };
        let table = data.get(offset..offset + n * 4)?;
        offset += n * 4;
        table.as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0], 255]).collect()
    } else {
        Vec::new()
    };

    let stride = (w * bit_count as usize).div_ceil(32) * 4;
    let pixels = data.get(offset..offset.checked_add(stride.checked_mul(h)?)?)?;
    let mut out = vec![0u8; w * h * 4];
    let mut any_alpha = false;
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let row = &pixels[src_y * stride..src_y * stride + stride];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let px: [u8; 4] = match bit_count {
                1 | 4 | 8 => {
                    let bits = bit_count as usize;
                    let bit_pos = x * bits;
                    let byte = row[bit_pos / 8];
                    let shift = 8 - bits - (bit_pos % 8);
                    let idx = ((byte >> shift) as usize) & ((1 << bits) - 1);
                    *palette.get(idx).unwrap_or(&[0, 0, 0, 255])
                }
                16 => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]) as u32;
                    [channel(v, masks[0]), channel(v, masks[1]), channel(v, masks[2]), 255]
                }
                24 => [row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255],
                32 => {
                    let v = u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]);
                    let a = if compression == BI_RGB {
                        row[x * 4 + 3]
                    } else if has_alpha_mask {
                        channel(v, masks[3])
                    } else {
                        255
                    };
                    any_alpha |= a != 0;
                    [channel(v, masks[0]), channel(v, masks[1]), channel(v, masks[2]), a]
                }
                _ => return None,
            };
            dst[x * 4..x * 4 + 4].copy_from_slice(&px);
        }
    }
    if bit_count == 32 && !any_alpha {
        // Most producers leave the "reserved" byte at 0: that means opaque, not invisible.
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Some(Rgba { width: w as u32, height: h as u32, pixels: out })
}

/// Bottom-up BGRA rows (no padding needed at 32 bpp).
fn bgra_bottom_up(img: &Rgba) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in (0..h).rev() {
        for px in img.pixels[y * w * 4..(y + 1) * w * 4].as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    out
}

/// `CF_DIB`: `BITMAPINFOHEADER`, 32 bpp `BI_RGB`, bottom-up (the most widely understood form).
pub(crate) fn build_dib(img: &Rgba) -> Vec<u8> {
    let bits = bgra_bottom_up(img);
    let mut out = Vec::with_capacity(40 + bits.len());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(img.width as i32).to_le_bytes());
    out.extend_from_slice(&(img.height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&BI_RGB.to_le_bytes());
    out.extend_from_slice(&(bits.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // ppm x/y, clr used/important
    out.extend_from_slice(&bits);
    out
}

/// `CF_DIBV5`: `BITMAPV5HEADER`, 32 bpp `BI_BITFIELDS` with an alpha mask, sRGB, bottom-up.
pub(crate) fn build_dibv5(img: &Rgba) -> Vec<u8> {
    let bits = bgra_bottom_up(img);
    let mut out = Vec::with_capacity(124 + bits.len());
    out.extend_from_slice(&124u32.to_le_bytes());
    out.extend_from_slice(&(img.width as i32).to_le_bytes());
    out.extend_from_slice(&(img.height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&BI_BITFIELDS.to_le_bytes());
    out.extend_from_slice(&(bits.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
        out.extend_from_slice(&mask.to_le_bytes());
    }
    out.extend_from_slice(&LCS_SRGB.to_le_bytes());
    out.extend_from_slice(&[0u8; 36 + 12]); // endpoints, gamma r/g/b
    out.extend_from_slice(&LCS_GM_IMAGES.to_le_bytes());
    out.extend_from_slice(&[0u8; 12]); // profile data/size, reserved
    debug_assert_eq!(out.len(), 124);
    out.extend_from_slice(&bits);
    out
}

/// Parses a `CF_HDROP` block (`DROPFILES` header + double-NUL-terminated path list).
pub(crate) fn parse_dropfiles(data: &[u8]) -> Vec<PathBuf> {
    let (Some(offset), Some(wide)) = (u32_at(data, 0), u32_at(data, 16)) else { return Vec::new() };
    let Some(list) = data.get(offset as usize..) else { return Vec::new() };
    let mut out = Vec::new();
    if wide != 0 {
        let units: Vec<u16> = list.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        for part in units.split(|&u| u == 0) {
            if part.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf16_lossy(part)));
        }
    } else {
        for part in list.split(|&b| b == 0) {
            if part.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf8_lossy(part).into_owned()));
        }
    }
    out
}

/// Builds a wide `CF_HDROP` block for `paths`.
pub(crate) fn build_dropfiles(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles: list starts after the 20-byte header
    out.extend_from_slice(&[0u8; 12]); // pt (x, y), fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.as_os_str().to_string_lossy().encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// `CF_UNICODETEXT` bytes: UTF-16LE with a terminating NUL.
pub(crate) fn utf16_nul_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: u32, h: u32) -> Rgba {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[(x * 40) as u8, (y * 60) as u8, 200, (100 + x + y) as u8]);
            }
        }
        Rgba { width: w, height: h, pixels }
    }

    #[test]
    fn dib_round_trip_keeps_alpha() {
        let img = sample(5, 3);
        assert_eq!(parse_dib(&build_dib(&img)).unwrap(), img);
        assert_eq!(parse_dib(&build_dibv5(&img)).unwrap(), img);
    }

    #[test]
    fn zero_alpha_bi_rgb_is_opaque() {
        let mut img = sample(2, 2);
        for px in img.pixels.as_chunks_mut::<4>().0 {
            px[3] = 0;
        }
        let parsed = parse_dib(&build_dib(&img)).unwrap();
        assert!(parsed.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert_eq!(parsed.pixels[0..3], img.pixels[0..3]);
    }

    fn header(w: i32, h: i32, bits: u16, compression: u32, clr_used: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&40u32.to_le_bytes());
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(&compression.to_le_bytes());
        v.extend_from_slice(&[0u8; 12]);
        v.extend_from_slice(&clr_used.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v
    }

    #[test]
    fn dib_24bit_top_down_with_padding() {
        // 3x2, top-down; 24 bpp rows are 9 bytes padded to 12.
        let mut d = header(3, -2, 24, BI_RGB, 0);
        d.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0, 0xAA, 0xAA, 0xAA]); // red, green, blue
        d.extend_from_slice(&[255, 255, 255, 0, 0, 0, 128, 128, 128, 0xAA, 0xAA, 0xAA]);
        let img = parse_dib(&d).unwrap();
        assert_eq!((img.width, img.height), (3, 2));
        assert_eq!(&img.pixels[0..12], &[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]);
        assert_eq!(&img.pixels[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn dib_8bit_palette_bottom_up() {
        let mut d = header(2, 2, 8, BI_RGB, 2);
        d.extend_from_slice(&[0, 0, 0, 0, 255, 0, 0, 0]); // palette: black, blue (BGRx)
        d.extend_from_slice(&[1, 1, 0, 0]); // bottom row: blue blue
        d.extend_from_slice(&[0, 1, 0, 0]); // top row: black blue
        let img = parse_dib(&d).unwrap();
        assert_eq!(&img.pixels[0..8], &[0, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(&img.pixels[8..16], &[0, 0, 255, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn dib_16bit_565_bitfields() {
        let mut d = header(1, 1, 16, BI_BITFIELDS, 0);
        for m in [0xF800u32, 0x07E0, 0x001F] {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.extend_from_slice(&0xF81Fu16.to_le_bytes()); // magenta
        d.extend_from_slice(&[0, 0]);
        let img = parse_dib(&d).unwrap();
        assert_eq!(img.pixels, vec![255, 0, 255, 255]);
    }

    #[test]
    fn dib_rejects_garbage() {
        assert!(parse_dib(&[]).is_none());
        assert!(parse_dib(&[1, 2, 3, 4, 5]).is_none());
        let mut d = header(100, 100, 32, BI_RGB, 0);
        d.extend_from_slice(&[0; 16]); // far too few pixels
        assert!(parse_dib(&d).is_none());
        assert!(parse_dib(&header(0, 5, 32, BI_RGB, 0)).is_none());
        assert!(parse_dib(&header(100_000, 100_000, 32, BI_RGB, 0)).is_none());
    }

    #[test]
    fn dropfiles_round_trip() {
        let paths = vec![PathBuf::from(r"C:\Temp\a b.txt"), PathBuf::from(r"D:\Ünïcode\dir")];
        assert_eq!(parse_dropfiles(&build_dropfiles(&paths)), paths);
        assert!(parse_dropfiles(&build_dropfiles(&[])).is_empty());
        assert!(parse_dropfiles(&[1, 2]).is_empty());
    }

    #[test]
    fn ansi_dropfiles() {
        let mut d = vec![20, 0, 0, 0];
        d.extend_from_slice(&[0; 16]);
        d.extend_from_slice(b"C:\\x.txt\0C:\\y\0\0");
        assert_eq!(parse_dropfiles(&d), vec![PathBuf::from(r"C:\x.txt"), PathBuf::from(r"C:\y")]);
    }

    #[test]
    fn utf16_helpers() {
        let bytes = utf16_nul_bytes("a😀");
        assert_eq!(bytes.len(), (1 + 2 + 1) * 2);
        assert_eq!(&bytes[bytes.len() - 2..], &[0, 0]);
    }
}
