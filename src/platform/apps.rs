//! Enumerates every Start-menu app (Win32 *and* Store/UWP) through the shell's
//! `AppsFolder`, and extracts their icons.

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, IShellItemImageFactory,
    KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::core::{Interface, PWSTR};

#[derive(Clone, Debug)]
pub struct AppEntry {
    /// Display name, e.g. "Visual Studio Code".
    pub name: String,
    /// AppUserModelID or parsing path; launch with `shell:AppsFolder\<app_id>`.
    pub app_id: String,
    /// Resolved executable/shortcut target for desktop apps (None for Store apps).
    pub target: Option<String>,
}

/// Enumerates apps, returning each entry with its live shell item (for icon extraction
/// on the same thread). Must be called on a COM STA thread.
pub fn enumerate() -> Vec<(AppEntry, IShellItem)> {
    match unsafe { enumerate_inner() } {
        Ok(v) => v,
        Err(e) => {
            log::error!("AppsFolder enumeration failed: {e}");
            Vec::new()
        }
    }
}

unsafe fn enumerate_inner() -> windows::core::Result<Vec<(AppEntry, IShellItem)>> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        let mut out = Vec::new();
        loop {
            let mut slot: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            let (Some(name), Some(app_id)) =
                (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_PARENTRELATIVEPARSING))
            else {
                continue;
            };
            let target = item
                .cast::<IShellItem2>()
                .ok()
                .and_then(|i2| i2.GetString(&PKEY_Link_TargetParsingPath).ok())
                .map(|p| take_pwstr(p))
                .filter(|s| !s.is_empty());
            if is_noise(&name, &app_id) {
                continue;
            }
            out.push((AppEntry { name, app_id, target }, item));
        }
        Ok(out)
    }
}

/// Uninstallers, readmes and help files clutter results.
fn is_noise(name: &str, app_id: &str) -> bool {
    let n = name.to_lowercase();
    let id = app_id.to_lowercase();
    n.starts_with("uninstall")
        || n.contains("read me")
        || n == "readme"
        || [".chm", ".txt", ".rtf", ".pdf", ".htm", ".html", ".url", ".ini", ".log"].iter().any(|ext| id.ends_with(ext))
}

unsafe fn display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    unsafe { item.GetDisplayName(sigdn).ok().map(|p| take_pwstr(p)) }
}

/// Copies a CoTaskMem-allocated string and frees it.
unsafe fn take_pwstr(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Shell icon for any path (exe, shortcut, folder, document). COM STA thread required.
pub fn icon_for_path(path: &std::path::Path, size: i32) -> Option<(usize, usize, Vec<u8>)> {
    let wide = super::wide(&path.to_string_lossy());
    let item: IShellItem = unsafe {
        windows::Win32::UI::Shell::SHCreateItemFromParsingName(windows::core::PCWSTR(wide.as_ptr()), None::<&IBindCtx>).ok()?
    };
    icon_rgba(&item, size)
}

/// Icon as straight (unpremultiplied) RGBA, `size`×`size` or larger.
pub fn icon_rgba(item: &IShellItem, size: i32) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let flags = SIIGBF(SIIGBF_ICONONLY.0 | SIIGBF_BIGGERSIZEOK.0);
        let bitmap = factory.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let result = hbitmap_to_rgba(bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        result
    }
}

unsafe fn hbitmap_to_rgba(bitmap: HBITMAP) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(bitmap.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 {
            return None;
        }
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
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if lines == 0 {
            return None;
        }
        let has_alpha = buf.chunks_exact(4).any(|p| p[3] != 0);
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            if !has_alpha {
                px[3] = 255;
            } else if px[3] > 0 {
                // Shell bitmaps are premultiplied; egui wants straight alpha here.
                let a = px[3] as u32;
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some((w as usize, h as usize, buf))
    }
}
