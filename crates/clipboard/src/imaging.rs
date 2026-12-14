//! PNG encode/decode, thumbnails and content hashing. Pure functions.

use std::io::Cursor;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageBuffer, ImageEncoder, ImageFormat, Rgba as Px};

use crate::{Error, THUMBNAIL_SIZE};

/// Images larger than this (pixels) are not recorded (an 8K screenshot is ~33 M).
pub(crate) const MAX_PIXELS: usize = 40_000_000;

/// A straight (unpremultiplied) RGBA8 image.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for Rgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rgba({}x{})", self.width, self.height)
    }
}

impl Rgba {
    pub fn into_tuple(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.pixels)
    }

    fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && (self.width as usize).saturating_mul(self.height as usize) <= MAX_PIXELS
            && self.pixels.len() == self.width as usize * self.height as usize * 4
    }
}

pub(crate) fn decode_png(bytes: &[u8]) -> Result<Rgba, Error> {
    let img = image::load_from_memory_with_format(bytes, ImageFormat::Png).map_err(|e| Error::Image(e.to_string()))?;
    let (width, height) = (img.width(), img.height());
    if (width as usize).saturating_mul(height as usize) > MAX_PIXELS {
        return Err(Error::Image("image too large".into()));
    }
    Ok(Rgba { width, height, pixels: img.into_rgba8().into_raw() })
}

pub(crate) fn encode_png(img: &Rgba) -> Result<Vec<u8>, Error> {
    if !img.is_valid() {
        return Err(Error::Image("invalid image buffer".into()));
    }
    let mut out = Vec::new();
    PngEncoder::new_with_quality(Cursor::new(&mut out), CompressionType::Fast, FilterType::Adaptive)
        .write_image(&img.pixels, img.width, img.height, ExtendedColorType::Rgba8)
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(out)
}

/// Scales `img` down (never up) to fit in [`THUMBNAIL_SIZE`]², keeping the aspect ratio.
pub(crate) fn thumbnail(img: &Rgba) -> Rgba {
    let (w, h) = (img.width, img.height);
    if w <= THUMBNAIL_SIZE && h <= THUMBNAIL_SIZE {
        return img.clone();
    }
    let scale = THUMBNAIL_SIZE as f64 / w.max(h) as f64;
    let tw = ((w as f64 * scale).round() as u32).clamp(1, THUMBNAIL_SIZE);
    let th = ((h as f64 * scale).round() as u32).clamp(1, THUMBNAIL_SIZE);
    let Some(view) = ImageBuffer::<Px<u8>, &[u8]>::from_raw(w, h, &img.pixels[..]) else {
        return Rgba { width: 1, height: 1, pixels: vec![0, 0, 0, 0] };
    };
    let small = image::imageops::thumbnail(&view, tw, th);
    Rgba { width: tw, height: th, pixels: small.into_raw() }
}

/// 64-bit FNV-1a; stable across runs and Rust versions (used for de-duplication on disk).
#[derive(Clone, Copy)]
pub(crate) struct Fnv(u64);

impl Fnv {
    pub fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub fn update(&mut self, bytes: &[u8]) -> &mut Self {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self
    }

    pub fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Rgba {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 77, 255 - (x % 200) as u8]);
            }
        }
        Rgba { width: w, height: h, pixels }
    }

    #[test]
    fn png_round_trip() {
        let img = gradient(37, 19);
        let png = encode_png(&img).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert_eq!(decode_png(&png).unwrap(), img);
    }

    #[test]
    fn png_rejects_bad_input() {
        assert!(decode_png(b"not a png").is_err());
        assert!(encode_png(&Rgba { width: 2, height: 2, pixels: vec![0; 3] }).is_err());
    }

    #[test]
    fn thumbnails_fit_and_keep_aspect() {
        let t = thumbnail(&gradient(1024, 512));
        assert_eq!((t.width, t.height), (256, 128));
        assert_eq!(t.pixels.len(), 256 * 128 * 4);
        let t = thumbnail(&gradient(300, 2000));
        assert_eq!((t.width, t.height), (38, 256));
        let t = thumbnail(&gradient(4000, 1));
        assert_eq!((t.width, t.height), (256, 1));
        let small = gradient(100, 50);
        assert_eq!(thumbnail(&small), small);
    }

    #[test]
    fn fnv_is_stable() {
        assert_eq!(Fnv::new().finish(), 0xcbf2_9ce4_8422_2325);
        assert_eq!(Fnv::new().update(b"a").finish(), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(Fnv::new().update(b"ab").finish(), Fnv::new().update(b"ba").finish());
    }
}
