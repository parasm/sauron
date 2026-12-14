//! Window icons as straight RGBA.

use std::path::Path;

use windows::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHDefExtractIconW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, DestroyIcon, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICON_SMALL2,
    ICONINFO, IMAGE_ICON, LR_COPYFROMRESOURCE, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON,
};
use windows::core::PCWSTR;

use crate::switcher::window_exe_path;
use crate::sys::{ensure_com, responsive_window, wide};

/// How long to wait for a window to answer `WM_GETICON`.
const GETICON_TIMEOUT_MS: u32 = 50;

/// An icon as straight (unpremultiplied) RGBA: `(width, height, pixels)`.
pub type RgbaImage = (u32, u32, Vec<u8>);

/// The window's icon as straight RGBA, preferably `size`×`size` (8–256).
///
/// Sources in order: `WM_GETICON` (`ICON_BIG`, then `ICON_SMALL2`; asked with a 50 ms
/// timeout and never of a hung window), the window class icon (`GCLP_HICON`,
/// `GCLP_HICONSM`), then the executable's icon via the shell. Icons of another size are
/// re-fetched from their resource at `size` when possible; otherwise the native size is
/// returned, so check the dimensions. Mask-only (monochrome/legacy) icons are handled.
///
/// Store/UWP apps are hosted by `ApplicationFrameHost`, which usually yields the generic
/// frame icon here; look those up by AppUserModelID through the shell instead.
pub fn window_icon_rgba(hwnd: isize, size: u32) -> Option<RgbaImage> {
    let hwnd = responsive_window(hwnd).ok()?;
    let size = size.clamp(8, 256) as i32;
    unsafe {
        for which in [ICON_BIG, ICON_SMALL2] {
            let mut result: usize = 0;
            let r = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(which as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                GETICON_TIMEOUT_MS,
                Some(&mut result),
            );
            if r.0 != 0
                && result != 0
                && let Some(img) = borrowed_icon_to_rgba(HICON(result as *mut _), size)
            {
                return Some(img);
            }
        }
        for index in [GCLP_HICON, GCLP_HICONSM] {
            let h = GetClassLongPtrW(hwnd, index);
            if h != 0 && let Some(img) = borrowed_icon_to_rgba(HICON(h as *mut _), size) {
                return Some(img);
            }
        }
    }
    let exe = window_exe_path(hwnd)?;
    exe_icon_rgba(&exe, size as u32)
}

/// The executable's own icon via the shell (`SHDefExtractIconW` at `size`, then
/// `SHGetFileInfoW`'s large icon).
pub fn exe_icon_rgba(exe: &Path, size: u32) -> Option<RgbaImage> {
    ensure_com();
    let size = size.clamp(8, 256) as i32;
    let path = wide(exe);
    unsafe {
        let mut hicon = HICON::default();
        let hr = SHDefExtractIconW(PCWSTR(path.as_ptr()), 0, 0, Some(&mut hicon), None, size as u32);
        if hr.is_ok() && !hicon.is_invalid() {
            let img = icon_to_rgba(hicon);
            let _ = DestroyIcon(hicon);
            if img.is_some() {
                return img;
            }
        }
        let mut info = SHFILEINFOW::default();
        let r = SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if r == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let img = borrowed_icon_to_rgba(info.hIcon, size);
        let _ = DestroyIcon(info.hIcon);
        img
    }
}

/// Converts an icon we do not own, re-sizing from its resource first when it is not
/// already `size`×`size` (`LR_COPYFROMRESOURCE` picks the best image in the icon group).
unsafe fn borrowed_icon_to_rgba(hicon: HICON, size: i32) -> Option<RgbaImage> {
    unsafe {
        let native = icon_size(hicon)?;
        if native == (size, size) || native.0 > size {
            // Right size, or larger (the UI can downsample better than StretchBlt).
            return icon_to_rgba(hicon);
        }
        if let Ok(copy) = CopyImage(HANDLE(hicon.0), IMAGE_ICON, size, size, LR_COPYFROMRESOURCE)
            && !copy.is_invalid()
        {
            let copy = HICON(copy.0);
            let img = icon_to_rgba(copy);
            let _ = DestroyIcon(copy);
            if img.is_some() {
                return img;
            }
        }
        icon_to_rgba(hicon)
    }
}

unsafe fn icon_size(hicon: HICON) -> Option<(i32, i32)> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(hicon, &mut ii).ok()?;
        let size = if !ii.hbmColor.is_invalid() {
            bitmap_size(ii.hbmColor)
        } else {
            bitmap_size(ii.hbmMask).map(|(w, h)| (w, h / 2))
        };
        delete_icon_bitmaps(&ii);
        size
    }
}

unsafe fn delete_icon_bitmaps(ii: &ICONINFO) {
    unsafe {
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
    }
}

unsafe fn bitmap_size(bitmap: HBITMAP) -> Option<(i32, i32)> {
    unsafe {
        let mut bm = BITMAP::default();
        let n = GetObjectW(HGDIOBJ(bitmap.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        (n != 0 && bm.bmWidth > 0 && bm.bmHeight != 0).then(|| (bm.bmWidth, bm.bmHeight.abs()))
    }
}

/// `HICON` → straight RGBA at the icon's own size.
unsafe fn icon_to_rgba(hicon: HICON) -> Option<RgbaImage> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(hicon, &mut ii).ok()?;
        let dc = CreateCompatibleDC(None);
        let color = (!ii.hbmColor.is_invalid()).then(|| dib_bgra(dc, ii.hbmColor)).flatten();
        let mask = (!ii.hbmMask.is_invalid()).then(|| dib_bgra(dc, ii.hbmMask)).flatten();
        let _ = DeleteDC(dc);
        delete_icon_bitmaps(&ii);
        compose_icon(color, mask)
    }
}

/// A bitmap's pixels as top-down 32-bit BGRA.
unsafe fn dib_bgra(dc: HDC, bitmap: HBITMAP) -> Option<(i32, i32, Vec<u8>)> {
    unsafe {
        let (w, h) = bitmap_size(bitmap)?;
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        (lines != 0).then_some((w, h, buf))
    }
}

/// Builds straight RGBA from an icon's colour and mask planes (both BGRA, as `GetDIBits`
/// returns them):
/// * colour with a used alpha channel → taken as is;
/// * colour without alpha → opaque where the AND mask is black;
/// * no colour plane → legacy icon: the mask is twice as tall, AND mask over XOR mask.
fn compose_icon(color: Option<(i32, i32, Vec<u8>)>, mask: Option<(i32, i32, Vec<u8>)>) -> Option<RgbaImage> {
    match color {
        Some((w, h, mut px)) => {
            let has_alpha = px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
            match (&mask, has_alpha) {
                (_, true) => {}
                (Some((mw, mh, m)), false) if (*mw, *mh) == (w, h) => {
                    for (p, m) in px.as_chunks_mut::<4>().0.iter_mut().zip(m.as_chunks::<4>().0) {
                        p[3] = if m[0] == 0 && m[1] == 0 && m[2] == 0 { 255 } else { 0 };
                    }
                }
                _ => px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255),
            }
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
            Some((w as u32, h as u32, px))
        }
        None => {
            let (w, mh, m) = mask?;
            let h = mh / 2;
            if h <= 0 {
                return None;
            }
            let n = (w * h) as usize;
            let (and, xor) = m.split_at(n * 4);
            let mut out = vec![0u8; n * 4];
            for i in 0..n {
                let (a, x, o) = (&and[i * 4..i * 4 + 4], &xor[i * 4..i * 4 + 4], &mut out[i * 4..i * 4 + 4]);
                let transparent = a[0] != 0 || a[1] != 0 || a[2] != 0;
                let inverted = transparent && (x[0] != 0 || x[1] != 0 || x[2] != 0);
                o[0] = x[2];
                o[1] = x[1];
                o[2] = x[0];
                // "Invert screen" pixels have no RGBA equivalent; show them as opaque colour.
                o[3] = if !transparent || inverted { 255 } else { 0 };
            }
            Some((w as u32, h as u32, out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bgra(pixels: &[[u8; 4]]) -> Vec<u8> {
        pixels.iter().flatten().copied().collect()
    }

    #[test]
    fn compose_alpha_icon_swaps_channels() {
        let color = Some((2, 1, bgra(&[[10, 20, 30, 128], [0, 0, 0, 0]])));
        let mask = Some((2, 1, bgra(&[[0, 0, 0, 0], [255, 255, 255, 0]])));
        let (w, h, px) = compose_icon(color, mask).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(px, vec![30, 20, 10, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn compose_no_alpha_uses_mask() {
        let color = Some((2, 1, bgra(&[[10, 20, 30, 0], [40, 50, 60, 0]])));
        let mask = Some((2, 1, bgra(&[[0, 0, 0, 0], [255, 255, 255, 0]])));
        let (_, _, px) = compose_icon(color, mask).unwrap();
        assert_eq!(px, vec![30, 20, 10, 255, 60, 50, 40, 0]);
    }

    #[test]
    fn compose_no_alpha_mismatched_mask_is_opaque() {
        let color = Some((1, 1, bgra(&[[1, 2, 3, 0]])));
        let mask = Some((2, 2, vec![0; 16]));
        assert_eq!(compose_icon(color, mask).unwrap().2, vec![3, 2, 1, 255]);
        let color = Some((1, 1, bgra(&[[1, 2, 3, 0]])));
        assert_eq!(compose_icon(color, None).unwrap().2, vec![3, 2, 1, 255]);
    }

    #[test]
    fn compose_mask_only_legacy_icon() {
        // 2×1 icon: mask bitmap is 2×2 (AND row, then XOR row).
        let and = [[0, 0, 0, 0], [255, 255, 255, 0]];
        let xor = [[0, 0, 255, 0], [0, 0, 0, 0]];
        let m: Vec<u8> = bgra(&and).into_iter().chain(bgra(&xor)).collect();
        let (w, h, px) = compose_icon(None, Some((2, 2, m))).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(px, vec![255, 0, 0, 255, 0, 0, 0, 0]);
        // Inverted pixel (AND=1, XOR=1) is rendered opaque.
        let m: Vec<u8> = bgra(&[[255, 255, 255, 0]]).into_iter().chain(bgra(&[[255, 255, 255, 0]])).collect();
        assert_eq!(compose_icon(None, Some((1, 2, m))).unwrap().2, vec![255, 255, 255, 255]);
        assert!(compose_icon(None, None).is_none());
        assert!(compose_icon(None, Some((1, 1, vec![0; 4]))).is_none());
    }

    /// Read-only: extracts an icon from a system executable.
    #[test]
    fn smoke_exe_icon() {
        let exe = Path::new(r"C:\Windows\System32\notepad.exe");
        if !exe.exists() {
            return;
        }
        let (w, h, px) = exe_icon_rgba(exe, 48).expect("notepad icon");
        assert!(w >= 16 && h >= 16, "{w}x{h}");
        assert_eq!(px.len(), (w * h * 4) as usize);
        let pixels = px.as_chunks::<4>().0;
        assert!(pixels.iter().any(|p| p[3] == 255), "some opaque pixels");
        assert!(pixels.iter().any(|p| p[3] == 0), "some transparent pixels");
    }

    /// Read-only: asks the foreground window (if any) for its icon; WM_GETICON is a query.
    #[test]
    fn smoke_foreground_window_icon() {
        let Some(hwnd) = crate::foreground_window() else { return };
        if let Some((w, h, px)) = window_icon_rgba(hwnd, 32) {
            assert_eq!(px.len(), (w * h * 4) as usize);
            println!("foreground icon {w}x{h}");
        } else {
            println!("foreground window has no icon");
        }
        assert!(window_icon_rgba(0, 32).is_none());
    }
}
