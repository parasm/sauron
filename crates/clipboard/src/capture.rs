//! Turning raw clipboard data into a history record plus blobs, and back into what `copy` puts on
//! the clipboard. Pure; reading and writing the clipboard is up to `win` and `mac`.

use std::path::PathBuf;
use std::time::SystemTime;

use crate::classify::{classify, preview};
use crate::imaging::{Fnv, Rgba, decode_png, encode_png, thumbnail};
use crate::persist::Payload;
use crate::store::{Record, to_ms};
use crate::{ClipKind, INLINE_TEXT_CHARS, ImageMeta};

/// HTML/RTF larger than this is not kept (Office can produce enormous RTF).
pub(crate) const MAX_RICH_BYTES: usize = 8 * 1024 * 1024;
/// Images (as they are on the clipboard) larger than this are not recorded.
pub(crate) const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// What the configuration says about recording.
#[derive(Clone, Debug)]
pub(crate) struct Rules {
    pub excluded_apps: Vec<String>,
    pub max_text_bytes: usize,
}

impl Rules {
    /// Whether to read the HTML and RTF that come with `text`. Formatting belongs to the whole
    /// text; it is dropped when the text has to be cut, so there is no point in fetching it.
    pub fn wants_formatting(&self, text: &str) -> bool {
        !is_cut(text, self.max_text_bytes)
    }
}

/// Outcome of looking at the clipboard after a change.
#[derive(Debug)]
pub(crate) enum Captured {
    /// Record this.
    Content(RawCapture),
    /// Private, excluded or Sauron's own: nothing to record.
    Nothing,
    /// The app is still filling the clipboard, or has just changed it again: look again shortly.
    #[cfg(target_os = "macos")]
    Unsettled,
}

/// A picture the way the clipboard has it.
#[derive(Debug)]
pub(crate) enum RawImage {
    Png(Vec<u8>),
    /// `CF_DIBV5` if present, else `CF_DIB`.
    #[cfg(any(windows, test))]
    Dib(Vec<u8>),
    #[cfg(target_os = "macos")]
    Tiff(Vec<u8>),
}

impl RawImage {
    fn decode(&self) -> Option<Rgba> {
        match self {
            RawImage::Png(png) => decode_png(png).ok(),
            #[cfg(any(windows, test))]
            RawImage::Dib(dib) => crate::formats::parse_dib(dib),
            // AppKit knows every kind of TIFF, and converts the colours to sRGB.
            #[cfg(target_os = "macos")]
            RawImage::Tiff(tiff) => sauron_mac::image::decode(tiff, crate::imaging::MAX_PIXELS)
                .map(|(width, height, pixels)| Rgba { width, height, pixels }),
        }
    }
}

/// What the monitor copied out of the clipboard.
#[derive(Debug, Default)]
pub(crate) struct RawCapture {
    pub text: Option<String>,
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
    pub image: Option<RawImage>,
    pub files: Vec<PathBuf>,
    pub source_app: Option<String>,
    pub at: Option<SystemTime>,
    /// Captured at start-up: a duplicate must not be moved to the top.
    pub seed: bool,
}

/// What `copy` puts on the clipboard.
#[derive(Debug)]
pub(crate) enum Content {
    /// Text, with its formatting unless only plain text is wanted.
    Text(Payload),
    /// An image, as PNG.
    Image(Vec<u8>),
    Files {
        paths: Vec<PathBuf>,
        /// Only the paths, as text.
        plain_text: bool,
    },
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

/// Whether there is nothing to see in `text`. On macOS, U+FFFC doesn't count either: text views copy
/// it in place of each picture in the text, and it is all the text there is when only a picture is
/// selected.
pub(crate) fn is_blank(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() || (cfg!(target_os = "macos") && c == '\u{FFFC}'))
}

/// Whether a text exceeds the configured limit (which is never taken lower than 16 bytes).
fn is_cut(text: &str, max_text_bytes: usize) -> bool {
    text.len() > max_text_bytes.max(16)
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
    if let Some(text) = raw.text.as_deref().filter(|t| !is_blank(t)) {
        let text = text.to_owned();
        return Some(build_text(raw, text, max_text_bytes));
    }
    let img = raw.image.as_ref()?.decode()?;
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
    let truncated = is_cut(&text, max_text_bytes);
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
    let png = match &raw.image {
        // Keep the producer's PNG bytes when that is what we decoded.
        Some(RawImage::Png(p)) => p.clone(),
        _ => encode_png(&img).ok()?,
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
            image: Some(RawImage::Png(encode_png(&img).unwrap())),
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
        assert!(build(text_capture(""), 1 << 20).is_none());
        assert!(build(RawCapture::default(), 1 << 20).is_none());
        // Nor are the stand-ins for pictures that macOS' text views copy.
        assert_eq!(build(text_capture("\u{FFFC}\n"), 1 << 20).is_none(), cfg!(target_os = "macos"));
        assert!(build(text_capture("a\u{FFFC}"), 1 << 20).is_some());
    }

    #[test]
    fn files_win_over_text() {
        const PATHS: [&str; 2] =
            if cfg!(windows) { [r"C:\Docs\report final.pdf", r"D:\"] } else { ["/Docs/report final.pdf", "/"] };
        let mut raw = text_capture("a.txt");
        raw.files = PATHS.map(PathBuf::from).to_vec();
        let b = build(raw, 1 << 20).unwrap();
        assert_eq!(b.rec.kind, ClipKind::Files);
        assert_eq!(b.rec.preview, format!("report final.pdf, {}", PATHS[1]));
        assert_eq!(b.rec.files.len(), 2);
        assert!(b.rec.text.is_none());
        // Same paths in a different case are the same files.
        let files = PATHS.map(|p| PathBuf::from(p.to_uppercase())).to_vec();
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
        let dib = RawImage::Dib(crate::formats::build_dibv5(&decoded));
        let raw = RawCapture { image: Some(dib), ..Default::default() };
        let from_dib = build(raw, 1 << 20).unwrap();
        assert_eq!(from_dib.rec.hash, b.rec.hash);
        assert_eq!(decode_png(&from_dib.image.unwrap().png).unwrap(), decoded);
        // Garbage image data yields nothing.
        let garbage = RawCapture { image: Some(RawImage::Png(vec![1, 2, 3])), ..Default::default() };
        assert!(build(garbage, 1 << 20).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn images_from_tiff() {
        // 2×1 pixels, straight from the TIFF specification: RGB, no compression, big endian.
        let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
        let entries: [(u16, u16, u32, u32); 10] = [
            (256, 3, 1, 2 << 16),     // width
            (257, 3, 1, 1 << 16),     // height
            (258, 3, 3, 8 + 2 + 124), // bits per sample, stored after the directory
            (259, 3, 1, 1 << 16),     // no compression
            (262, 3, 1, 2 << 16),     // RGB
            (273, 4, 1, 8 + 2 + 130), // where the pixels are
            (277, 3, 1, 3 << 16),     // samples per pixel
            (278, 3, 1, 1 << 16),     // rows per strip
            (279, 4, 1, 6),           // bytes of pixels
            (284, 3, 1, 1 << 16),     // chunky
        ];
        tiff.extend((entries.len() as u16).to_be_bytes());
        for (tag, kind, count, value) in entries {
            tiff.extend(tag.to_be_bytes());
            tiff.extend(kind.to_be_bytes());
            tiff.extend(count.to_be_bytes());
            tiff.extend(value.to_be_bytes());
        }
        tiff.extend([0; 4]); // no further directory
        tiff.extend([0, 8, 0, 8, 0, 8]);
        tiff.extend([255, 255, 255, 0, 0, 0]);
        let raw = RawCapture { image: Some(RawImage::Tiff(tiff)), ..Default::default() };
        let b = build(raw, 1 << 20).unwrap();
        assert_eq!(b.rec.image, Some(ImageMeta { width: 2, height: 1 }));
        let png = b.image.unwrap().png;
        assert_eq!(decode_png(&png).unwrap().pixels, [255, 255, 255, 255, 0, 0, 0, 255], "stored as PNG");
        let garbage = RawCapture { image: Some(RawImage::Tiff(vec![1, 2, 3])), ..Default::default() };
        assert!(build(garbage, 1 << 20).is_none());
    }

    #[test]
    fn formatting_is_only_wanted_for_whole_texts() {
        let rules = |max_text_bytes| Rules { excluded_apps: Vec::new(), max_text_bytes };
        assert!(rules(20).wants_formatting(&"x".repeat(20)));
        assert!(!rules(20).wants_formatting(&"x".repeat(21)));
        assert!(rules(0).wants_formatting(&"x".repeat(16)) && !rules(0).wants_formatting(&"x".repeat(17)));
    }

    #[test]
    fn truncate_bytes_respects_boundaries() {
        assert_eq!(truncate_bytes("héllo", 2), "h");
        assert_eq!(truncate_bytes("héllo", 3), "hé");
        assert_eq!(truncate_bytes("abc", 10), "abc");
    }
}
