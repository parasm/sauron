//! Reads the text selected in another app: through Accessibility where the app answers,
//! which touches neither the keyboard nor the clipboard; otherwise by sending it Cmd+C, and
//! putting the clipboard back afterwards. If it couldn't be put back, it isn't touched.

use std::time::{Duration, Instant};

use sauron_clipboard::ignore_change;
use sauron_mac::app::frontmost_pid;
use sauron_mac::keys::{self, Mods};
use sauron_mac::pasteboard::{CONCEALED, Pasteboard, Snapshot};

use crate::platform::selection::NOTHING_SELECTED;

/// How long the other app may take to copy.
const PATIENCE: Duration = Duration::from_millis(1200);
/// How much longer to look out for a copy that arrives after all.
const LATE: Duration = Duration::from_secs(3);

/// The selection of `target` (a window handle, see docs/MACOS.md). May take a second or two
/// when it has to copy. Needs the Accessibility permission. The error is meant for the user.
pub fn capture(target: Option<isize>) -> Result<String, String> {
    let text = match sauron_mac::selection::selected_text(target) {
        Ok(Some(text)) => text,
        Ok(None) => copy_selection(target)?,
        Err(e) => {
            log::debug!("selection: {e}");
            if !sauron_mac::permissions::accessibility() {
                return Err(sauron_mac::Error::NotTrusted.to_string()); // no point in pressing keys either
            }
            copy_selection(target)?
        }
    };
    if text.trim().is_empty() { Err(NOTHING_SELECTED.into()) } else { Ok(text) }
}

fn copy_selection(target: Option<isize>) -> Result<String, String> {
    if let Some(h) = target {
        if let Err(e) = sauron_mac::window::activate(h) {
            // Without the right app in front, Cmd+C would copy from some other one.
            log::debug!("selection: activate failed: {e}");
            return Err(format!("Couldn't get back to the window you came from: {e}"));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    let app = frontmost_pid();
    let clipboard = Pasteboard::general();
    let (before, saved) = borrow(&clipboard)?;
    keys::wait_for_modifiers_up(Duration::from_millis(500));
    keys::tap(keys::keycode_for_char('c').unwrap_or(keys::C), Mods::CMD).map_err(|e| e.to_string())?;
    match wait_for_change(&clipboard, before, PATIENCE, || true) {
        Some(copied) => Ok(take_and_give_back(&clipboard, &saved, copied).unwrap_or_default()),
        None => {
            // Usually nothing is selected, and nothing will come. But a busy app may still copy, and
            // that would cost the user what they had on the clipboard.
            let _ = std::thread::Builder::new().name("sauron-late-copy".into()).spawn(move || {
                // Once the user is in a third app, or back in this one after seeing the Eye, a change
                // is their own doing.
                let own = Some(std::process::id() as i32);
                let eye_seen = std::cell::Cell::new(false);
                let undisturbed = || {
                    let front = frontmost_pid();
                    eye_seen.set(eye_seen.get() || front == own);
                    front == own || (front == app && !eye_seen.get())
                };
                if let Some(copied) = wait_for_change(&clipboard, before, LATE, undisturbed) {
                    log::debug!("selection: the copy came late");
                    take_and_give_back(&clipboard, &saved, copied);
                }
            });
            Err(NOTHING_SELECTED.into())
        }
    }
}

/// What is on the clipboard and its change count, provided that it can be given back unharmed.
fn borrow(clipboard: &Pasteboard) -> Result<(i64, Snapshot), String> {
    // Its app may have kept a password from the user's other devices, or want to clear it after a
    // while. Neither survives a loan.
    if clipboard.has_type(CONCEALED) {
        return Err("A password is on the clipboard, which Sauron won't touch. Copy the text yourself, then run this again".into());
    }
    let before = clipboard.change_count();
    let saved = clipboard.snapshot();
    if clipboard.can_give_back(&saved) {
        Ok((before, saved))
    } else {
        Err("What is on the clipboard is too large to put back afterwards. Copy the text yourself, then run this again".into())
    }
}

fn wait_for_change(clipboard: &Pasteboard, before: i64, patience: Duration, go_on: impl Fn() -> bool) -> Option<i64> {
    let start = Instant::now();
    while start.elapsed() < patience && go_on() {
        std::thread::sleep(Duration::from_millis(30));
        let count = clipboard.change_count();
        if count != before {
            return Some(count);
        }
    }
    None
}

/// Reads what was copied and puts the user's own content back. Neither is a new copy for the
/// clipboard history.
fn take_and_give_back(clipboard: &Pasteboard, saved: &Snapshot, copied: i64) -> Option<String> {
    ignore_change(copied);
    let text = clipboard.read_text();
    match clipboard.give_back(saved, copied) {
        Ok(Some(count)) => ignore_change(count),
        Ok(None) => log::debug!("selection: the clipboard has changed again; leaving it alone"),
        Err(e) => log::warn!("could not put the clipboard back: {e}"),
    }
    text
}

#[cfg(test)]
mod tests {
    use sauron_mac::pasteboard::{SNAPSHOT_MAX_BYTES, TIFF};

    use super::*;

    #[test]
    fn a_loan_and_its_end() {
        let p = Pasteboard::unique();
        p.write_text("the user's", false).unwrap();
        let (before, saved) = borrow(&p).unwrap();
        assert_eq!(wait_for_change(&p, before, Duration::from_millis(40), || true), None);
        let copied = p.write_text("the selection", false).unwrap();
        assert_eq!(wait_for_change(&p, before, PATIENCE, || true), Some(copied));
        assert_eq!(take_and_give_back(&p, &saved, copied).as_deref(), Some("the selection"));
        assert_eq!(p.read_text().as_deref(), Some("the user's"));
    }

    #[test]
    fn some_things_are_not_borrowed() {
        let p = Pasteboard::unique();
        p.write_text("hunter2", true).unwrap();
        assert!(borrow(&p).unwrap_err().starts_with("A password"));
        p.write(&[(TIFF, vec![0; SNAPSHOT_MAX_BYTES + 1])]).unwrap();
        assert!(borrow(&p).unwrap_err().contains("too large"));
        assert!(p.has_type(TIFF), "still there");
    }
}
