//! Shell icons on Windows; see [`crate::icon`] for the rules and the cache.
//!
//! Ordinary files are resolved through `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` + the system image
//! list, which never touches the file itself (so cloud placeholders are never hydrated).
//! Executables, shortcuts, `.ico` files and folders are resolved with
//! `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)` (icons only, never thumbnails).

use std::path::Path;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_FLAGS, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_LARGE, SHIL_SMALL, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{Interface, PCWSTR};

use super::fs::to_wide;
use crate::icon::Rgba;

/// Extensions whose icon is embedded in the file (or its target), cached per path.
pub(crate) const PER_PATH_EXTS: &[&str] = &["exe", "lnk", "ico", "url", "cpl", "scr", "msc", "appref-ms"];

/// Icon for ordinary files with this (lowercase, possibly empty) extension.
pub(crate) fn ext_icon(ext: &str, size: u32) -> Option<Rgba> {
    let name = if ext.is_empty() { "file".to_string() } else { format!("file.{ext}") };
    attr_icon(&name, FILE_ATTRIBUTE_NORMAL, size).or_else(|| attr_icon("file", FILE_ATTRIBUTE_NORMAL, size))
}

/// The plain folder icon.
pub(crate) fn folder_icon(size: u32) -> Option<Rgba> {
    attr_icon("folder", FILE_ATTRIBUTE_DIRECTORY, size)
}

/// Icon for a *hypothetical* item with this name and attributes (no file access).
fn attr_icon(name: &str, attrs: FILE_FLAGS_AND_ATTRIBUTES, size: u32) -> Option<Rgba> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sfi = SHFILEINFOW::default();
    let flags = SHGFI_FLAGS(SHGFI_USEFILEATTRIBUTES.0 | SHGFI_SYSICONINDEX.0);
    unsafe {
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            attrs,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ok == 0 {
            return None;
        }
        // The image lists stop at 48 px for most types (jumbo pads small icons into a
        // 256 canvas), so cap here; per-path icons go through the image factory instead.
        let shil = match size {
            0..=16 => SHIL_SMALL,
            17..=32 => SHIL_LARGE,
            _ => SHIL_EXTRALARGE,
        };
        let list: IImageList = SHGetImageList(shil as i32).ok()?;
        let hicon = list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0).ok()?;
        if hicon.is_invalid() {
            return None;
        }
        let out = hicon_to_rgba(hicon);
        let _ = DestroyIcon(hicon);
        out
    }
}

/// Icon of the real item at `path` (folders, exe, lnk, ico...), via the shell image factory.
pub(crate) fn path_icon(path: &Path, size: u32) -> Option<Rgba> {
    let wide = to_wide(path);
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let flags = SIIGBF(SIIGBF_ICONONLY.0 | SIIGBF_BIGGERSIZEOK.0);
        let bitmap = factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, flags).ok()?;
        let result = hbitmap_to_rgba(bitmap, true);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        result
    }
}

/// Reads a bitmap as top-down 32-bit BGRA and converts to RGBA. `premultiplied` tells
/// whether the source alpha is premultiplied (shell image factory) or straight (icons).
unsafe fn hbitmap_to_rgba(bitmap: HBITMAP, premultiplied: bool) -> Option<Rgba> {
    unsafe {
        let (w, h, mut buf) = dib_bytes(bitmap)?;
        let has_alpha = buf.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            if !has_alpha {
                px[3] = 255;
            } else if premultiplied && px[3] > 0 && px[3] < 255 {
                let a = px[3] as u32;
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some((w, h, buf))
    }
}

/// Raw top-down BGRA pixels of a bitmap.
unsafe fn dib_bytes(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(bitmap.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        (lines != 0).then_some((w as u32, h as u32, buf))
    }
}

/// Converts an HICON to straight RGBA using its colour bitmap, falling back to the mask
/// for alpha when the colour bitmap carries none.
unsafe fn hicon_to_rgba(hicon: HICON) -> Option<Rgba> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &mut info).ok()?;
        let color = (!info.hbmColor.is_invalid()).then_some(info.hbmColor);
        let mask = (!info.hbmMask.is_invalid()).then_some(info.hbmMask);
        let result = (|| {
            let (w, h, mut buf) = dib_bytes(color?)?;
            let pixels = buf.as_chunks_mut::<4>().0;
            let has_alpha = pixels.iter().any(|p| p[3] != 0);
            if !has_alpha {
                // 1-bpp mask read as 32-bit: white (0xFF) = transparent.
                let mask_px = mask.and_then(|m| dib_bytes(m)).filter(|(mw, mh, _)| *mw == w && *mh == h);
                match mask_px {
                    Some((_, _, mbuf)) => {
                        for (px, mp) in pixels.iter_mut().zip(mbuf.as_chunks::<4>().0) {
                            px[3] = if mp[0] == 0 { 255 } else { 0 };
                        }
                    }
                    None => pixels.iter_mut().for_each(|px| px[3] = 255),
                }
            }
            pixels.iter_mut().for_each(|px| px.swap(0, 2));
            Some((w, h, buf))
        })();
        if let Some(c) = color {
            let _ = DeleteObject(HGDIOBJ(c.0));
        }
        if let Some(m) = mask {
            let _ = DeleteObject(HGDIOBJ(m.0));
        }
        result
    }
}
