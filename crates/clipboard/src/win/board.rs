//! The clipboard behind a history: recording what is on it, and putting entries back.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use super::clipboard::{
    CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, Clipboard, format_name, formats, sequence_number, source_app,
};
use super::input;
use super::monitor::Monitor;
use crate::capture::{Captured, Content, MAX_IMAGE_BYTES, MAX_RICH_BYTES, RawCapture, RawImage, Rules};
use crate::formats::{build_dib, build_dibv5, build_dropfiles, parse_dropfiles};
use crate::imaging::decode_png;
use crate::privacy::{FormatProbe, exclusion_reason, is_app_excluded, needs_dword};
use crate::{Error, Result};

/// How long `paste` waits for the target window to become foreground.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(300);

/// The system clipboard.
pub(crate) struct Board {
    /// `GetClipboardSequenceNumber()` right after our last write.
    last_own_seq: AtomicU32,
}

impl Board {
    pub fn new() -> Self {
        Self { last_own_seq: AtomicU32::new(u32::MAX) }
    }

    /// Something the user should know, if recording doesn't work. On Windows it always does.
    pub fn notice(&self) -> Option<&'static str> {
        None
    }

    /// Starts the monitor. It calls `on_change` for the content there is now (with `true`) and
    /// after each change.
    pub fn watch(self: &Arc<Self>, mut on_change: impl FnMut(bool) -> bool + Send + 'static) -> Result<Monitor> {
        let mut first = true;
        let monitor = Monitor::spawn(move || {
            on_change(std::mem::take(&mut first));
        })?;
        // Seed with whatever is on the clipboard now.
        monitor.poke();
        Ok(monitor)
    }

    /// Looks at the clipboard and takes what may be recorded.
    pub fn capture(&self, rules: &Rules, seed: bool) -> Captured {
        if sequence_number() == self.last_own_seq.load(Ordering::Acquire) {
            return Captured::Nothing;
        }
        let cb = match Clipboard::open(8) {
            Ok(cb) => cb,
            Err(_) => {
                log::debug!("clipboard: could not open the clipboard to record a change");
                return Captured::Nothing;
            }
        };
        let present = cb.formats();
        let f = formats();
        if present.contains(&f.marker) {
            return Captured::Nothing; // Our own write (the sequence check lost a race).
        }
        let probes: Vec<FormatProbe> = present
            .iter()
            .filter_map(|&id| {
                let name = format_name(id)?;
                let dword = if needs_dword(&name) { cb.read_dword(id) } else { None };
                Some(FormatProbe { name, dword })
            })
            .collect();
        if let Some(reason) = exclusion_reason(&probes) {
            log::debug!("clipboard: skipped private content ({reason})");
            return Captured::Nothing;
        }
        let app = source_app();
        if let Some(app) = app.as_deref().filter(|a| is_app_excluded(a, &rules.excluded_apps)) {
            log::debug!("clipboard: skipped content from excluded app {app}");
            return Captured::Nothing;
        }
        let mut raw = read_raw(&cb, &present, rules);
        raw.source_app = app;
        raw.seed = seed;
        Captured::Content(raw)
    }

    /// Replaces the clipboard's content with that of the entry `id`.
    pub fn write(&self, id: u64, content: &Content) -> Result<()> {
        let f = formats();
        // Decoding a large image takes a while: do it before the clipboard is open.
        let image = match content {
            Content::Image(png) => Some(decode_png(png)?),
            _ => None,
        };
        let cb = Clipboard::open(6)?;
        cb.empty()?;
        match content {
            Content::Image(png) => {
                cb.set_bytes(f.png, png)?;
                if let Some(img) = &image {
                    cb.set_bytes(CF_DIBV5, &build_dibv5(img))?;
                    cb.set_bytes(CF_DIB, &build_dib(img))?;
                }
            }
            Content::Files { paths, plain_text } => {
                let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n");
                cb.set_text(&text)?;
                if !plain_text {
                    cb.set_bytes(CF_HDROP, &build_dropfiles(paths))?;
                    cb.set_copy_drop_effect()?;
                }
            }
            Content::Text(payload) => {
                cb.set_text(&payload.text)?;
                if let Some(h) = &payload.html {
                    cb.set_bytes(f.html, h)?;
                }
                if let Some(r) = &payload.rtf {
                    cb.set_bytes(f.rtf, r)?;
                }
            }
        }
        cb.set_bytes(f.marker, &id.to_le_bytes())?;
        // The sequence number already reflects our writes; the update message only goes out on close.
        self.last_own_seq.store(sequence_number(), Ordering::Release);
        Ok(())
    }

    /// Whether [`paste`](Self::paste) into this window can work, as far as that is known before trying.
    pub fn check_target(&self, target: Option<isize>) -> Result<()> {
        match target {
            Some(hwnd) if !input::is_window(hwnd) => Err(Error::InvalidWindow),
            _ => Ok(()),
        }
    }

    /// Windows needs no permission for pressing keys in other apps.
    pub fn check_permission(&self) -> Result<()> {
        Ok(())
    }

    /// Pastes what is on the clipboard into the target. Blocks; for a worker thread.
    pub fn paste(&self, target: Option<isize>) -> Result<()> {
        if let Some(hwnd) = target
            && !input::focus_window(hwnd, FOCUS_TIMEOUT)
        {
            log::warn!("clipboard: target window did not come to the foreground; pasting anyway");
        }
        input::send_ctrl_v();
        Ok(())
    }
}

/// Reads the formats we care about from the open clipboard. `present` is the enumerated list.
fn read_raw(cb: &Clipboard, present: &[u32], rules: &Rules) -> RawCapture {
    let f = formats();
    let has = |id: u32| present.contains(&id);
    let mut raw = RawCapture { at: Some(SystemTime::now()), ..Default::default() };
    if has(CF_HDROP) {
        raw.files = cb.read_bytes(CF_HDROP).map(|b| parse_dropfiles(&b)).unwrap_or_default();
    }
    if has(CF_UNICODETEXT) {
        raw.text = cb.read_text();
    }
    if let Some(text) = raw.text.as_deref().filter(|t| !t.trim().is_empty()) {
        if rules.wants_formatting(text) {
            let read = |id| if has(id) { cb.read_bytes(id).filter(|b| b.len() <= MAX_RICH_BYTES) } else { None };
            (raw.html, raw.rtf) = (read(f.html), read(f.rtf));
        }
    } else if raw.files.is_empty() {
        let read = |id| if has(id) { cb.read_bytes(id).filter(|b| b.len() <= MAX_IMAGE_BYTES) } else { None };
        raw.image = read(f.png).map(RawImage::Png);
        if raw.image.is_none() {
            // Only the better of the two, even if it turns out to be too large.
            raw.image = read(if has(CF_DIBV5) { CF_DIBV5 } else { CF_DIB }).map(RawImage::Dib);
        }
    }
    raw
}
