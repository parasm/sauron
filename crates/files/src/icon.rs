//! Shell icons as straight-alpha RGBA, with a process-wide cache.
//!
//! Ordinary files are cached per extension and resolved through
//! `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` + the system image list, which never touches
//! the file itself (so cloud placeholders are never hydrated). Executables, shortcuts,
//! `.ico` files and folders carry their own icon and are cached per path, resolved with
//! `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)` (icons only, never thumbnails).
//!
//! **Threading:** call on a thread that has initialised COM as an STA
//! (`CoInitializeEx(None, COINIT_APARTMENTTHREADED)`), e.g. the app's icon worker.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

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

use crate::winfs::{stat, to_wide};

/// `(width, height, straight RGBA bytes)`.
pub type Rgba = (u32, u32, Vec<u8>);

/// Extensions whose icon is embedded in the file (or its target), cached per path.
const PER_PATH_EXTS: &[&str] = &["exe", "lnk", "ico", "url", "cpl", "scr", "msc", "appref-ms"];
const CACHE_CAP: usize = 4096;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Key {
    Ext(String),
    Path(String),
    Folder,
}

type IconCache = HashMap<(Key, u32), Option<Arc<Rgba>>>;

static CACHE: LazyLock<Mutex<IconCache>> = LazyLock::new(Mutex::default);

/// Shell icon for `path` as straight (unpremultiplied) RGBA, at least `size`×`size` when
/// available (exact size is not guaranteed; scale on the caller's side). `None` when the
/// shell has nothing to offer. Results are cached: per extension for ordinary files, per
/// path for folders, executables, shortcuts and `.ico` files.
///
/// Must run on a COM-initialised STA thread; never reads file contents of ordinary files
/// and never produces thumbnails.
pub fn icon_rgba(path: &Path, size: u32) -> Option<Rgba> {
    let size = size.clamp(8, 256);
    let key = key_for(path);
    if let Some(hit) = CACHE.lock().ok()?.get(&(key.clone(), size)) {
        return hit.as_ref().map(|a| (**a).clone());
    }
    let result = match &key {
        Key::Ext(ext) => ext_icon(ext, size),
        Key::Folder => attr_icon("folder", FILE_ATTRIBUTE_DIRECTORY, size),
        Key::Path(_) => path_icon(path, size).or_else(|| {
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            ext_icon(&ext, size)
        }),
    };
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= CACHE_CAP {
            cache.clear();
        }
        cache.insert((key, size), result.clone());
    }
    result.map(|a| (*a).clone())
}

/// Drops every cached icon (e.g. after a theme change).
pub fn clear_icon_cache() {
    if let Ok(mut c) = CACHE.lock() {
        c.clear();
    }
}

fn key_for(path: &Path) -> Key {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match stat(path) {
        Some(m) if m.is_cloud() => {
            if m.is_dir() {
                Key::Folder
            } else {
                Key::Ext(ext)
            }
        }
        Some(m) if m.is_dir() => Key::Path(crate::config::path_key(path)),
        Some(_) if PER_PATH_EXTS.contains(&ext.as_str()) => Key::Path(crate::config::path_key(path)),
        Some(_) => Key::Ext(ext),
        None if ext.is_empty() => Key::Folder,
        None => Key::Ext(ext),
    }
}

fn ext_icon(ext: &str, size: u32) -> Option<Arc<Rgba>> {
    let name = if ext.is_empty() { "file".to_string() } else { format!("file.{ext}") };
    attr_icon(&name, FILE_ATTRIBUTE_NORMAL, size).or_else(|| attr_icon("file", FILE_ATTRIBUTE_NORMAL, size))
}

/// Icon for a *hypothetical* item with this name and attributes (no file access).
fn attr_icon(name: &str, attrs: FILE_FLAGS_AND_ATTRIBUTES, size: u32) -> Option<Arc<Rgba>> {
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
        out.map(Arc::new)
    }
}

/// Icon of the real item at `path` (folders, exe, lnk, ico...), via the shell image factory.
fn path_icon(path: &Path, size: u32) -> Option<Arc<Rgba>> {
    let wide = to_wide(path);
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let flags = SIIGBF(SIIGBF_ICONONLY.0 | SIIGBF_BIGGERSIZEOK.0);
        let bitmap = factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, flags).ok()?;
        let result = hbitmap_to_rgba(bitmap, true);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        result.map(Arc::new)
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    #[test]
    fn keys_group_ordinary_files_by_extension() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.TXT");
        let b = d.path().join("b.txt");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        assert_eq!(key_for(&a), key_for(&b));
        assert_eq!(key_for(&a), Key::Ext("txt".into()));
        assert!(matches!(key_for(d.path()), Key::Path(_)));
        let exe = d.path().join("tool.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert!(matches!(key_for(&exe), Key::Path(_)));
        assert_eq!(key_for(&d.path().join("gone.pdf")), Key::Ext("pdf".into()));
        assert_eq!(key_for(&d.path().join("gone")), Key::Folder);
    }

    /// Talks to the real shell (read-only icon lookup). Run with:
    /// cargo test -- --ignored shell_icons_decode
    #[test]
    #[ignore = "uses the live shell icon cache"]
    fn shell_icons_decode() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("note.txt");
        std::fs::write(&f, b"x").unwrap();
        for (p, size) in [(f.as_path(), 32u32), (d.path(), 48), (f.as_path(), 16)] {
            let (w, h, px) = icon_rgba(p, size).expect("icon");
            assert!(w >= size.min(16) && h >= size.min(16), "{w}x{h} for {size}");
            assert_eq!(px.len(), (w * h * 4) as usize);
            let pixels = px.as_chunks::<4>().0;
            assert!(pixels.iter().any(|c| c[3] > 0), "fully transparent icon");
            assert!(pixels.iter().any(|c| c[3] == 0), "no transparency at all (mask lost?)");
        }
        let again = icon_rgba(&f, 32).unwrap();
        assert_eq!(again, icon_rgba(&f, 32).unwrap(), "cache is stable");
        clear_icon_cache();
        unsafe { CoUninitialize() };
    }
}
