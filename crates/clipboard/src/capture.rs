//! Turning raw clipboard data into a history record plus blobs. Pure apart from `read_raw`.

use std::path::PathBuf;
use std::time::SystemTime;

use crate::classify::{classify, preview};
use crate::formats::parse_dib;
use crate::imaging::{Fnv, Rgba, decode_png, encode_png, thumbnail};
use crate::persist::Payload;
use crate::store::{Record, to_ms};
use crate::win::clipboard::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, Clipboard, formats};
use crate::{ClipKind, INLINE_TEXT_CHARS, ImageMeta};

/// HTML/RTF larger than this is not kept (Office can produce enormous RTF).
const MAX_RICH_BYTES: usize = 8 * 1024 * 1024;
/// Images (PNG or DIB) larger than this are not recorded.
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// What the monitor copied out of the clipboard.
#[derive(Debug, Default)]
pub(crate) struct RawCapture {
    pub text: Option<String>,
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
    pub png: Option<Vec<u8>>,
    /// `CF_DIBV5` if present, else `CF_DIB`.
    pub dib: Option<Vec<u8>>,
    pub files: Vec<PathBuf>,
    pub source_app: Option<String>,
    pub at: Option<SystemTime>,
    /// Captured at start-up: a duplicate must not be moved to the top.
    pub seed: bool,
}

/// Reads the formats we care about from the open clipboard. `formats` is the enumerated list.
pub(crate) fn read_raw(cb: &Clipboard, present: &[u32], source_app: Option<String>, seed: bool) -> RawCapture {
    let f = formats();
    let has = |id: u32| present.contains(&id);
    let mut raw = RawCapture { source_app, at: Some(SystemTime::now()), seed, ..Default::default() };
    if has(CF_HDROP) {
        raw.files = cb.read_bytes(CF_HDROP).map(|b| crate::formats::parse_dropfiles(&b)).unwrap_or_default();
    }
    if has(CF_UNICODETEXT) {
        raw.text = cb.read_text();
    }
    if raw.text.as_ref().is_some_and(|t| !t.trim().is_empty()) {
        if has(f.html) {
            raw.html = cb.read_bytes(f.html).filter(|b| b.len() <= MAX_RICH_BYTES);
        }
        if has(f.rtf) {
            raw.rtf = cb.read_bytes(f.rtf).filter(|b| b.len() <= MAX_RICH_BYTES);
        }
    } else if raw.files.is_empty() {
        if has(f.png) {
            raw.png = cb.read_bytes(f.png).filter(|b| b.len() <= MAX_IMAGE_BYTES);
        }
        if raw.png.is_none() {
            let id = if has(CF_DIBV5) {
                Some(CF_DIBV5)
            } else if has(CF_DIB) {
                Some(CF_DIB)
            } else {
                None
            };
            raw.dib = id.and_then(|id| cb.read_bytes(id)).filter(|b| b.len() <= MAX_IMAGE_BYTES);
        }
    }
    raw
}

/// An image ready to store.
pub(crate) struct BuiltImage {
    pub png: Vec<u8>,
    pub thumb_png: Vec<u8>,
    pub thumb: Rgba,
}

/// A capture turned into a record (id 0, assigned by the store) and its blobs.
pub(crate) struct Built {
    pub rec: Record,
    pub payload: Option<Payload>,
    pub image: Option<BuiltImage>,
    pub seed: bool,
}

/// Cuts `s` to at most `max` bytes on a char boundary.
pub(crate) fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn base_record(kind: ClipKind, preview: String, raw: &RawCapture, hash: u64) -> Record {
    Record {
        id: 0,
        kind,
        title: None,
        preview,
        text: None,
        files: Vec::new(),
        image: None,
        source_app: raw.source_app.clone(),
        copied_at_ms: to_ms(raw.at.unwrap_or_else(SystemTime::now)),
        pinned: false,
        char_count: 0,
        truncated: false,
        hash,
        payload: false,
        rich: false,
    }
}

/// Builds the record for `raw`. Priority: files, then text (with HTML/RTF), then image.
/// Returns `None` for empty or undecodable content.
pub(crate) fn build(raw: RawCapture, max_text_bytes: usize) -> Option<Built> {
    if !raw.files.is_empty() {
        return Some(build_files(raw));
    }
    if let Some(text) = raw.text.as_deref().filter(|t| !t.trim().is_empty()) {
        let text = text.to_owned();
        return Some(build_text(raw, text, max_text_bytes));
    }
    let img = if let Some(png) = &raw.png {
        decode_png(png).ok()
    } else if let Some(dib) = &raw.dib {
        parse_dib(dib)
    } else {
        None
    }?;
    build_image(raw, img)
}

fn build_files(raw: RawCapture) -> Built {
    let names: Vec<String> = raw
        .files
        .iter()
        .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()))
        .collect();
    let mut hasher = Fnv::new();
    for p in &raw.files {
        hasher.update(p.as_os_str().to_string_lossy().to_lowercase().as_bytes()).update(&[0]);
    }
    let mut rec = base_record(ClipKind::Files, preview(&names.join(", ")), &raw, hasher.finish());
    rec.files = raw.files;
    Built { rec, payload: None, image: None, seed: raw.seed }
}

fn build_text(raw: RawCapture, text: String, max_text_bytes: usize) -> Built {
    let full_chars = text.chars().count();
    let kept = truncate_bytes(&text, max_text_bytes.max(16));
    let truncated = kept.len() < text.len();
    let hash = Fnv::new().update(kept.as_bytes()).finish();
    let mut rec = base_record(classify(kept), preview(kept), &raw, hash);
    rec.char_count = full_chars;
    rec.truncated = truncated;
    let inline: String = kept.chars().take(INLINE_TEXT_CHARS).collect();
    let needs_payload = inline.len() < kept.len();
    // Formatting belongs to the whole text; drop it when the text was cut.
    let (html, rtf) = if truncated { (None, None) } else { (raw.html, raw.rtf) };
    rec.rich = html.is_some() || rtf.is_some();
    rec.payload = needs_payload || rec.rich;
    rec.text = Some(inline);
    let payload = rec.payload.then(|| Payload { text: kept.to_owned(), html, rtf });
    Built { rec, payload, image: None, seed: raw.seed }
}

fn build_image(raw: RawCapture, img: Rgba) -> Option<Built> {
    let mut hasher = Fnv::new();
    hasher.update(&img.width.to_le_bytes()).update(&img.height.to_le_bytes()).update(&img.pixels);
    let png = match &raw.png {
        // Keep the producer's PNG bytes when that is what we decoded.
        Some(p) => p.clone(),
        None => encode_png(&img).ok()?,
    };
    let thumb = thumbnail(&img);
    let thumb_png = encode_png(&thumb).ok()?;
    let mut rec = base_record(ClipKind::Image, format!("Image {}×{}", img.width, img.height), &raw, hasher.finish());
    rec.image = Some(ImageMeta { width: img.width, height: img.height });
    Some(Built { rec, payload: None, image: Some(BuiltImage { png, thumb_png, thumb }), seed: raw.seed })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn text_capture(text: &str) -> RawCapture {
        RawCapture { text: Some(text.into()), source_app: Some("notepad.exe".into()), ..Default::default() }
    }

    pub fn image_capture(w: u32, h: u32) -> RawCapture {
        let mut pixels = Vec::new();
        for i in 0..(w * h) {
            pixels.extend_from_slice(&[(i % 251) as u8, (i % 13) as u8, 9, 255]);
        }
        let img = Rgba { width: w, height: h, pixels };
        RawCapture {
            png: Some(encode_png(&img).unwrap()),
            source_app: Some("mspaint.exe".into()),
            ..Default::default()
        }
    }

    #[test]
    fn text_is_classified_and_hashed() {
        let b = build(text_capture("  https://example.com/a  "), 1 << 20).unwrap();
        assert_eq!(b.rec.kind, ClipKind::Link);
        assert_eq!(b.rec.preview, "https://example.com/a");
        assert_eq!(b.rec.text.as_deref(), Some("  https://example.com/a  "));
        assert_eq!(b.rec.char_count, 25);
        assert!(!b.rec.truncated && !b.rec.payload && !b.rec.rich);
        assert!(b.payload.is_none() && b.image.is_none());
        let same = build(text_capture("  https://example.com/a  "), 1 << 20).unwrap();
        assert_eq!(b.rec.hash, same.rec.hash);
        assert_ne!(b.rec.hash, build(text_capture("other"), 1 << 20).unwrap().rec.hash);
    }

    #[test]
    fn rich_text_goes_to_payload() {
        let mut raw = text_capture("bold");
        raw.html = Some(b"<b>bold</b>".to_vec());
        let b = build(raw, 1 << 20).unwrap();
        assert!(b.rec.payload && b.rec.rich);
        let p = b.payload.unwrap();
        assert_eq!(p.text, "bold");
        assert_eq!(p.html.as_deref(), Some(&b"<b>bold</b>"[..]));
        assert!(p.rtf.is_none());
    }

    #[test]
    fn long_text_is_truncated_and_loses_formatting() {
        let text = "é".repeat(1000); // 2000 bytes
        let mut raw = text_capture(&text);
        raw.rtf = Some(b"{\\rtf1}".to_vec());
        let b = build(raw, 1001).unwrap(); // odd cap lands inside a char
        assert!(b.rec.truncated);
        assert_eq!(b.rec.char_count, 1000);
        assert_eq!(b.rec.text.as_deref().map(|t| t.chars().count()), Some(500));
        assert!(!b.rec.rich && !b.rec.payload && b.payload.is_none());
        // Longer than the inline cap but within the byte cap: full text in the payload.
        let text = "x".repeat(INLINE_TEXT_CHARS + 10);
        let b = build(text_capture(&text), 1 << 20).unwrap();
        assert!(!b.rec.truncated && b.rec.payload && !b.rec.rich);
        assert_eq!(b.rec.text.as_deref().map(str::len), Some(INLINE_TEXT_CHARS));
        assert_eq!(b.payload.unwrap().text, text);
    }

    #[test]
    fn whitespace_only_text_is_ignored() {
        assert!(build(text_capture("  \r\n\t"), 1 << 20).is_none());
        assert!(build(RawCapture::default(), 1 << 20).is_none());
    }

    #[test]
    fn files_win_over_text() {
        let mut raw = text_capture("C:\\a.txt");
        raw.files = vec![PathBuf::from(r"C:\Docs\report final.pdf"), PathBuf::from(r"D:\")];
        let b = build(raw, 1 << 20).unwrap();
        assert_eq!(b.rec.kind, ClipKind::Files);
        assert_eq!(b.rec.preview, "report final.pdf, D:\\");
        assert_eq!(b.rec.files.len(), 2);
        assert!(b.rec.text.is_none());
        // Same paths in a different case are the same files.
        let files = vec![PathBuf::from(r"c:\docs\REPORT FINAL.pdf"), PathBuf::from(r"d:\")];
        let raw2 = RawCapture { files, ..Default::default() };
        assert_eq!(build(raw2, 1 << 20).unwrap().rec.hash, b.rec.hash);
    }

    #[test]
    fn text_wins_over_image() {
        let mut raw = image_capture(4, 4);
        raw.text = Some("cells".into());
        assert_eq!(build(raw, 1 << 20).unwrap().rec.kind, ClipKind::Text);
    }

    #[test]
    fn images_from_png_and_dib() {
        let b = build(image_capture(600, 300), 1 << 20).unwrap();
        assert_eq!(b.rec.kind, ClipKind::Image);
        assert_eq!(b.rec.image, Some(ImageMeta { width: 600, height: 300 }));
        assert_eq!(b.rec.preview, "Image 600×300");
        let img = b.image.unwrap();
        assert_eq!((img.thumb.width, img.thumb.height), (256, 128));
        assert_eq!(decode_png(&img.thumb_png).unwrap(), img.thumb);
        let decoded = decode_png(&img.png).unwrap();
        // Same pixels delivered as a DIB hash identically (dedupe across producers).
        let raw = RawCapture { dib: Some(crate::formats::build_dibv5(&decoded)), ..Default::default() };
        let from_dib = build(raw, 1 << 20).unwrap();
        assert_eq!(from_dib.rec.hash, b.rec.hash);
        assert_eq!(decode_png(&from_dib.image.unwrap().png).unwrap(), decoded);
        // Garbage image data yields nothing.
        assert!(build(RawCapture { png: Some(vec![1, 2, 3]), ..Default::default() }, 1 << 20).is_none());
    }

    #[test]
    fn truncate_bytes_respects_boundaries() {
        assert_eq!(truncate_bytes("héllo", 2), "h");
        assert_eq!(truncate_bytes("héllo", 3), "hé");
        assert_eq!(truncate_bytes("abc", 10), "abc");
    }
}
