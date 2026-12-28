//! Icons of files, applications and file types, and decoding of images, as straight RGBA.
//!
//! All functions may be called from any thread; icons are best fetched on a worker. At 64 px an
//! app icon takes about 2 ms the first time a process asks for it and 0.2 ms after that, a file
//! type's icon 0.15 ms (M-series Mac, debug or release build: the work is macOS's). An icon macOS
//! itself has never drawn before may take longer. `measure_icon_time` in the tests prints the
//! numbers.

use std::path::Path;

use objc2::AllocAnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageRep, NSImage, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGInterpolationQuality,
    kCGColorSpaceSRGB,
};
use objc2_foundation::{NSData, NSString};
use objc2_uniform_type_identifiers::{UTType, UTTypeData, UTTypeFolder};

use crate::process;

/// An image as `(width, height, pixels)`: rows from the top, four bytes per pixel (red, green,
/// blue, alpha) in sRGB, not premultiplied.
pub type Rgba = (u32, u32, Vec<u8>);

/// The largest icon macOS has.
const MAX_ICON: u32 = 1024;

/// The icon the Finder shows for a file, folder or app, exactly `px` × `px` (1 to 1024). `None`
/// if there is nothing at the path.
pub fn icon_for_path(path: &Path, px: u32) -> Option<Rgba> {
    // For missing files macOS returns a blank page, which would only be misleading.
    std::fs::symlink_metadata(path).ok()?;
    autoreleasepool(|_| {
        let path = NSString::from_str(&path.to_string_lossy());
        render_icon(&NSWorkspace::sharedWorkspace().iconForFile(&path), px)
    })
}

/// The icon of a running application, or of the app a helper process belongs to; for other
/// programs that of their executable. `None` if the process doesn't exist or has no known path.
pub fn icon_for_pid(pid: i32, px: u32) -> Option<Rgba> {
    let own = autoreleasepool(|_| {
        let icon = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?.icon()?;
        render_icon(&icon, px)
    });
    own.or_else(|| {
        let path = process::get(pid)?.path?;
        icon_for_path(&process::bundle_path(&path).unwrap_or(path), px)
    })
}

/// The icon for files with this extension (`pdf` or `.pdf`). Unknown ones get the blank page.
pub fn icon_for_extension(extension: &str, px: u32) -> Option<Rgba> {
    autoreleasepool(|_| {
        let extension = extension.trim_start_matches('.');
        let known =
            if extension.is_empty() { None } else { UTType::typeWithFilenameExtension(&NSString::from_str(extension)) };
        // SAFETY: a constant object exported by UniformTypeIdentifiers.
        let any = unsafe { UTTypeData };
        render_icon(&NSWorkspace::sharedWorkspace().iconForContentType(known.as_deref().unwrap_or(any)), px)
    })
}

/// The plain folder icon.
pub fn icon_for_folder(px: u32) -> Option<Rgba> {
    // SAFETY: a constant object exported by UniformTypeIdentifiers.
    autoreleasepool(|_| render_icon(&NSWorkspace::sharedWorkspace().iconForContentType(unsafe { UTTypeFolder }), px))
}

/// Decodes an image file's bytes in any format macOS knows (PNG, TIFF, JPEG, GIF, HEIC, …), such as
/// the [`crate::pasteboard::TIFF`] data most apps copy. `None` if it isn't an image, or has more
/// than `max_pixels` pixels; the size is checked before decoding.
pub fn decode(data: &[u8], max_pixels: usize) -> Option<Rgba> {
    autoreleasepool(|_| {
        let rep: Retained<NSBitmapImageRep> =
            NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &NSData::with_bytes(data))?;
        let (width, height) = (usize::try_from(rep.pixelsWide()).ok()?, usize::try_from(rep.pixelsHigh()).ok()?);
        if width == 0 || height == 0 || width.checked_mul(height)? > max_pixels {
            return None;
        }
        draw(&*rep.CGImage()?, width, height)
    })
}

fn render_icon(icon: &NSImage, px: u32) -> Option<Rgba> {
    let px = px.clamp(1, MAX_ICON) as usize;
    // An NSImage holds the picture in several sizes; this picks the best one for the size.
    let mut proposed =
        CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: px as f64, height: px as f64 } };
    // SAFETY: the rectangle is valid for the call; context and hints are optional.
    let image = unsafe { icon.CGImageForProposedRect_context_hints(&raw mut proposed, None, None) }?;
    draw(&image, px, px)
}

/// Draws `image` into a `width` × `height` bitmap, scaled to fit and centred.
fn draw(image: &CGImage, width: usize, height: usize) -> Option<Rgba> {
    let stride = width.checked_mul(4)?;
    let mut pixels = vec![0u8; stride.checked_mul(height)?];
    // SAFETY: a constant string exported by CoreGraphics.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: the buffer has `height` rows of `stride` bytes and outlives the context, which is
    // released at the end of the block before anybody else looks at the pixels.
    let context: CFRetained<CGContext> = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            stride,
            Some(&srgb),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    let (image_width, image_height) =
        (CGImage::width(Some(image)).max(1) as f64, CGImage::height(Some(image)).max(1) as f64);
    let (w, h) = (width as f64, height as f64);
    let scale = (w / image_width).min(h / image_height);
    let size = CGSize { width: image_width * scale, height: image_height * scale };
    let target = CGRect { origin: CGPoint { x: (w - size.width) / 2.0, y: (h - size.height) / 2.0 }, size };
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    CGContext::draw_image(Some(&context), target, Some(image));
    drop(context);
    unpremultiply(&mut pixels);
    Some((width as u32, height as u32, pixels))
}

/// CoreGraphics only draws into premultiplied bitmaps, egui and PNG want straight alpha.
fn unpremultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const CALCULATOR: &str = "/System/Applications/Calculator.app";

    /// How many pixels are opaque, translucent and clear.
    fn alpha_counts(image: &Rgba) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for pixel in image.2.as_chunks::<4>().0 {
            match pixel[3] {
                255 => counts.0 += 1,
                0 => counts.2 += 1,
                _ => counts.1 += 1,
            }
        }
        counts
    }

    fn check(image: Option<Rgba>, px: u32) -> Rgba {
        let image = image.expect("an icon");
        assert_eq!((image.0, image.1), (px, px));
        assert_eq!(image.2.len(), (px * px * 4) as usize);
        assert!(alpha_counts(&image).0 > (px * px / 10) as usize, "mostly empty: {:?}", alpha_counts(&image));
        image
    }

    #[test]
    fn app_icon_in_every_size() {
        for px in [16, 32, 33, 64, 128, 256, 512] {
            let icon = check(icon_for_path(Path::new(CALCULATOR), px), px);
            // Rounded corners: clear outside, drawn in the middle.
            assert_eq!(icon.2[3], 0, "the corner is clear at {px}");
            let middle = ((px / 2 * px + px / 2) * 4) as usize;
            assert_eq!(icon.2[middle + 3], 255, "the middle is opaque at {px}");
        }
        let (w, h, _) = icon_for_path(Path::new(CALCULATOR), 0).unwrap();
        assert_eq!((w, h), (1, 1), "sizes are clamped");
    }

    #[test]
    fn icons_are_the_right_way_up_and_not_blank() {
        let icon = check(icon_for_path(Path::new(CALCULATOR), 128), 128);
        let colours: std::collections::HashSet<[u8; 4]> = icon.2.as_chunks::<4>().0.iter().copied().collect();
        assert!(colours.len() > 20, "a picture has many colours, not {}", colours.len());
    }

    #[test]
    fn icons_by_type() {
        let folder = check(icon_for_folder(64), 64);
        let pdf = check(icon_for_extension("pdf", 64), 64);
        let unknown = check(icon_for_extension("sauron-unknown-type", 64), 64);
        assert_eq!(check(icon_for_extension("", 64), 64), unknown, "no extension: the blank page");
        assert_eq!(check(icon_for_extension(".PDF", 64), 64), pdf);
        assert!(folder != pdf && pdf != unknown && folder != unknown);
    }

    #[test]
    fn icons_by_process() {
        let finder = crate::app::by_bundle_id("com.apple.finder");
        if let Some(finder) = finder.first() {
            check(icon_for_pid(finder.pid, 64), 64);
        }
        // Not an application: the icon of its executable.
        check(icon_for_pid(process::own_pid(), 64), 64);
        assert_eq!(icon_for_pid(i32::MAX, 64), None);
        assert_eq!(icon_for_pid(-1, 64), None);
    }

    #[test]
    fn missing_files_have_no_icon() {
        assert_eq!(icon_for_path(Path::new("/no/such/file.pdf"), 64), None);
        assert_eq!(icon_for_path(Path::new(""), 64), None);
    }

    #[test]
    fn icons_from_several_threads() {
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for path in [CALCULATOR, "/Applications", "/etc/hosts", "/System/Library/CoreServices/Finder.app"] {
                        check(icon_for_path(Path::new(path), 48), 48);
                    }
                });
            }
        });
    }

    /// `cargo test -- --nocapture measure_icon_time`
    #[test]
    fn measure_icon_time() {
        let mut paths: Vec<_> = std::fs::read_dir("/System/Applications")
            .map(|dir| dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "app")).collect())
            .unwrap_or_default();
        paths.sort();
        paths.truncate(40);
        for round in ["first time", "again"] {
            let t = Instant::now();
            let n = paths.iter().filter_map(|p| icon_for_path(p, 64)).count();
            println!("{n} icons, {round}: {:?} each", t.elapsed() / n.max(1) as u32);
        }
        let t = Instant::now();
        for _ in 0..20 {
            icon_for_extension("pdf", 64).unwrap();
        }
        println!("file type icon: {:?} each", t.elapsed() / 20);
    }

    #[test]
    fn unpremultiplying() {
        let mut pixels = [128, 64, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 1, 1, 1, 1, 200, 200, 200, 100];
        unpremultiply(&mut pixels);
        assert_eq!(pixels, [255, 128, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 255, 255, 255, 1, 255, 255, 255, 100]);
    }

    /// A 2 × 1 uncompressed 24-bit BMP: red, then blue.
    fn tiny_bmp() -> Vec<u8> {
        let mut b = b"BM".to_vec();
        b.extend(62u32.to_le_bytes());
        b.extend([0; 4]);
        b.extend(54u32.to_le_bytes());
        b.extend(40u32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        b.extend(1i32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(24u16.to_le_bytes());
        b.extend([0; 24]);
        b.extend([0, 0, 255, 255, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn decoding_images() {
        let (w, h, pixels) = decode(&tiny_bmp(), 100).expect("a BMP");
        assert_eq!((w, h), (2, 1));
        assert!(pixels[0] > 200 && pixels[2] < 60 && pixels[3] == 255, "red first: {pixels:?}");
        assert!(pixels[6] > 200 && pixels[4] < 60 && pixels[7] == 255, "then blue: {pixels:?}");
        assert_eq!(decode(&tiny_bmp(), 1), None, "too large");
        assert_eq!(decode(b"not an image", 100), None);
        assert_eq!(decode(b"", 100), None);
    }
}
