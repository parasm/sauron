//! Typing and pasting: removes the keyword, inserts the snippet, puts the caret in its place.
//!
//! **Looking again.** This takes time: another expansion may have to finish first, the app that copied
//! may need seconds to hand over what is on the clipboard, long text is typed in pieces. The keys go
//! to whatever is in front when they are posted, so before each step after a wait the caller is asked
//! whether the text still belongs there ([`StillOk`]).
//!
//! **The clipboard** is only borrowed. What can be typed instead is typed whenever the clipboard
//! couldn't be given back as it was.
//!
//! What to do, and in which order, is decided here against the small [`Keyboard`] trait, so that
//! tests can watch it happen on paper. [`SystemKeyboard`] does it for real, through `sauron-mac`,
//! whose events the tap recognises and ignores.

use std::sync::Mutex;
use std::time::Duration;

use sauron_mac::keys::{self, Mods};
use sauron_mac::pasteboard::{CONCEALED, Pasteboard, ReadAccess, SNAPSHOT_MAX_BYTES, Snapshot};
use sauron_mac::{Error, permissions};
use unicode_segmentation::UnicodeSegmentation;

use crate::expander::SkipReason;
use crate::expander::delivery::{InjectOptions, InsertMethod, has_breaks, use_unicode};
use crate::expander::matcher::Delimiter;
use crate::placeholders::Rendered;

/// Presses per batch; [`InjectOptions::key_delay`] passes after each batch.
const BATCH: usize = 16;
/// Between two presses of a batch. The window server may drop events that arrive all at once.
const PRESS_GAP: Duration = Duration::from_millis(1);
/// How long to wait after ⌘V before pressing anything else. Many apps (all those built on Chromium)
/// take the detour through the menu for ⌘V and would handle a key that follows at once before
/// the text has arrived.
const PASTE_SETTLES: Duration = Duration::from_millis(100);
/// How many visible characters are typed before looking again whether the user is still there.
const PIECE: usize = 100;

/// Says whether text may still go to where the user is now, or why not. Asked many times, so it has to
/// be quick.
pub(in crate::expander) type StillOk<'a> = &'a dyn Fn() -> Result<(), SkipReason>;

/// Deletes `delete_chars` characters before the caret, inserts `rendered.text`, re-types
/// `restore_delimiter` and finally moves the caret left to `rendered.cursor`.
///
/// Stops as soon as `still_ok` objects. If that happens before the text went out, its reason is
/// returned and the clipboard is untouched, though the characters to delete may be gone already.
///
/// Blocking (sleeps for the configured delays); call from a worker thread. Without the Accessibility
/// permission nothing happens at all.
pub(in crate::expander) fn inject(
    rendered: &Rendered,
    delete_chars: usize,
    restore_delimiter: Option<Delimiter>,
    opts: &InjectOptions,
    still_ok: StillOk<'_>,
) -> Result<InsertMethod, SkipReason> {
    // The expander and "Paste to active app" may meet; one at a time, or they would mix up their
    // keys and each other's idea of what was on the clipboard.
    static TURN: Mutex<()> = Mutex::new(());

    if !permissions::accessibility() {
        return Err(failed(Error::NotTrusted));
    }
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let clipboard = Pasteboard::general();
    let readable = !matches!(clipboard.read_access(), ReadAccess::Asks | ReadAccess::Denied);
    let max_bytes = SNAPSHOT_MAX_BYTES;
    Injection { keyboard: &SystemKeyboard, clipboard: &clipboard, readable, max_bytes, opts, still_ok }.run(
        rendered,
        delete_chars,
        restore_delimiter,
    )
}

fn failed(e: Error) -> SkipReason {
    SkipReason::Failed(e.to_string())
}

/// What the injection needs a keyboard for.
trait Keyboard {
    /// Presses a key `times` times without modifiers.
    fn press(&self, keycode: u16, times: usize, gap: Duration) -> Result<(), Error>;
    /// Types text, whatever the keyboard layout.
    fn type_text(&self, text: &str, gap: Duration) -> Result<(), Error>;
    /// ⌘V.
    fn paste(&self) -> Result<(), Error>;
}

/// Posts events to the application in front.
struct SystemKeyboard;

impl Keyboard for SystemKeyboard {
    fn press(&self, keycode: u16, times: usize, gap: Duration) -> Result<(), Error> {
        keys::presses(keycode, times, gap)
    }

    fn type_text(&self, text: &str, gap: Duration) -> Result<(), Error> {
        keys::type_text_paced(text, gap)
    }

    fn paste(&self) -> Result<(), Error> {
        keys::tap_char('v', Mods::CMD)
    }
}

struct Injection<'a, K> {
    keyboard: &'a K,
    clipboard: &'a Pasteboard,
    /// Whether what is on the clipboard can be read, and so be put back, without macOS asking the user.
    readable: bool,
    /// How much of the clipboard is kept at most, to be put back.
    max_bytes: usize,
    opts: &'a InjectOptions,
    still_ok: StillOk<'a>,
}

/// How the text gets there.
enum Delivery {
    Type,
    /// With what was on the clipboard, if that could be read.
    Paste(Option<Snapshot>),
}

impl<K: Keyboard> Injection<'_, K> {
    fn run(
        &self,
        rendered: &Rendered,
        delete_chars: usize,
        restore_delimiter: Option<Delimiter>,
    ) -> Result<InsertMethod, SkipReason> {
        (self.still_ok)()?;
        self.press(keys::DELETE, delete_chars)?;

        // A character goes in together with the text; only Enter and Tab have to be real keys.
        let mut text = unix_lines(&rendered.text);
        let delimiter_key = match restore_delimiter {
            Some(Delimiter::Char(c)) => {
                text.push(c);
                None
            }
            Some(Delimiter::Enter) => Some(keys::RETURN),
            Some(Delimiter::Tab) => Some(keys::TAB),
            None => None,
        };
        let left = rendered.cursor.map_or(0, |cursor| {
            left_presses(&rendered.text, cursor, restore_delimiter) + usize::from(delimiter_key.is_some())
        });

        let previous = match self.delivery(&rendered.text) {
            Delivery::Type => {
                self.type_text(&text)?;
                self.finish(delimiter_key, left)?;
                return Ok(InsertMethod::Unicode);
            }
            Delivery::Paste(previous) => previous,
        };
        // Reading the clipboard may have taken seconds. Nothing is on it yet that has to go again.
        (self.still_ok)()?;
        let ours = self.clipboard.write_text(&text, true).map_err(failed)?;
        let result = self.keyboard.paste().map_err(failed).and_then(|()| {
            if delimiter_key.is_some() || left > 0 {
                std::thread::sleep(PASTE_SETTLES);
            }
            self.finish(delimiter_key, left)
        });
        // Whatever happened, the user gets the clipboard back.
        std::thread::sleep(self.opts.clipboard_restore_delay);
        match previous {
            Some(previous) => put_back(self.clipboard, &previous, ours),
            None => log::debug!("snippets: the clipboard can't be read; leaving the pasted text in place"),
        }
        result.map(|()| InsertMethod::Clipboard)
    }

    /// Decides between typing and pasting, and in the latter case saves what is on the clipboard. That
    /// can take a while.
    ///
    /// Long text is better pasted, but not at the price of a clipboard that can't be put back as it
    /// was: then it is typed, only slower. Text with line breaks or tabs is always pasted, because
    /// Return and Tab might send or submit it half-way.
    fn delivery(&self, text: &str) -> Delivery {
        if use_unicode(text, self.opts.unicode_limit) {
            return Delivery::Type;
        }
        let can_type = !has_breaks(text);
        // Passwords better stay untouched: their app may have kept them from the user's other devices,
        // or want to clear them after a while, and neither survives being put back by us.
        if can_type && (!self.readable || self.clipboard.has_type(CONCEALED)) {
            return Delivery::Type;
        }
        if !self.readable {
            return Delivery::Paste(None);
        }
        let previous = self.clipboard.snapshot_up_to(self.max_bytes);
        if self.clipboard.can_give_back(&previous) {
            return Delivery::Paste(Some(previous));
        }
        if can_type {
            return Delivery::Type;
        }
        log::warn!(
            "snippets: the clipboard is too large or too slow to read, or macOS doesn't allow it; \
             some of it is lost, because the snippet has to be pasted"
        );
        Delivery::Paste(Some(previous))
    }

    fn type_text(&self, text: &str) -> Result<(), SkipReason> {
        for piece in pieces(text) {
            (self.still_ok)()?;
            self.keyboard.type_text(piece, self.opts.key_delay).map_err(failed)?;
        }
        Ok(())
    }

    /// The keys after the text. If the user has moved on they are left out, since Return might send
    /// something there; the text did arrive, so this is no failure.
    fn finish(&self, delimiter: Option<u16>, left: usize) -> Result<(), SkipReason> {
        if delimiter.is_none() && left == 0 {
            return Ok(());
        }
        if let Err(reason) = (self.still_ok)() {
            log::debug!("snippets: leaving out the keys after the text: {reason}");
            return Ok(());
        }
        if let Some(key) = delimiter {
            self.press(key, 1)?;
        }
        self.press(keys::LEFT, left)
    }

    fn press(&self, keycode: u16, times: usize) -> Result<(), SkipReason> {
        let mut rest = times;
        while rest > 0 {
            let batch = rest.min(BATCH);
            self.keyboard.press(keycode, batch, PRESS_GAP).map_err(failed)?;
            std::thread::sleep(self.opts.key_delay);
            rest -= batch;
        }
        Ok(())
    }
}

/// Cuts text into pieces of [`PIECE`] visible characters, so none is cut in half.
fn pieces(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let end = rest.grapheme_indices(true).nth(PIECE).map_or(rest.len(), |(start, _)| start);
        let (piece, tail) = rest.split_at(end);
        rest = tail;
        (!piece.is_empty()).then_some(piece)
    })
}

/// How often to press Left to get from the end of the text (and of a delimiter character behind it)
/// to the caret position. The arrow moves by what the user sees as one character, so an emoji made
/// of five `char`s is one press.
fn left_presses(text: &str, cursor: usize, delimiter: Option<Delimiter>) -> usize {
    let mut tail: String = text.chars().skip(cursor).collect();
    if let Some(Delimiter::Char(c)) = delimiter {
        tail.push(c);
    }
    unix_lines(&tail).graphemes(true).count()
}

/// Puts the user's clipboard back, see [`Pasteboard::give_back`].
fn put_back(clipboard: &Pasteboard, previous: &Snapshot, ours: i64) {
    match clipboard.give_back(previous, ours) {
        Ok(Some(_)) => {}
        Ok(None) => log::debug!("snippets: the clipboard has changed meanwhile; leaving it alone"),
        Err(e) => log::warn!("snippets: could not restore the clipboard: {e}"),
    }
}

/// Line breaks the way Mac applications expect them in clipboard text.
fn unix_lines(text: &str) -> String {
    if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.to_owned() }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use sauron_mac::pasteboard::{AUTO_GENERATED, HTML, TIFF, TRANSIENT, UTF8_TEXT};

    use super::*;

    /// Writes down what would have happened, and what was on the (private) clipboard at ⌘V.
    struct Paper<'a> {
        clipboard: &'a Pasteboard,
        log: RefCell<Vec<String>>,
        /// Lets pasting fail, as it does without the permission.
        broken: bool,
        /// Copies something else while the text is being pasted.
        interfere: bool,
        /// The user goes somewhere else after this many steps.
        leaves_after: Option<usize>,
    }

    impl<'a> Paper<'a> {
        fn new(clipboard: &'a Pasteboard) -> Self {
            Self { clipboard, log: RefCell::default(), broken: false, interfere: false, leaves_after: None }
        }

        fn note(&self, what: String) {
            self.log.borrow_mut().push(what);
        }

        /// Runs an injection of `text` with these settings changed.
        fn inject(&self, rendered: &Rendered, limits: Limits, delimiter: Option<Delimiter>) -> Injected {
            let still_ok = || match self.leaves_after {
                Some(steps) if self.log.borrow().len() >= steps => Err(SkipReason::ForegroundChanged),
                _ => Ok(()),
            };
            let Limits { readable, max_bytes, delete } = limits;
            let (clipboard, opts, still_ok) = (self.clipboard, &FAST, &still_ok);
            Injection { keyboard: self, clipboard, readable, max_bytes, opts, still_ok }
                .run(rendered, delete, delimiter)
        }
    }

    type Injected = Result<InsertMethod, SkipReason>;

    /// What differs from test to test.
    #[derive(Clone, Copy)]
    struct Limits {
        readable: bool,
        max_bytes: usize,
        delete: usize,
    }

    const USUAL: Limits = Limits { readable: true, max_bytes: 10_000, delete: 0 };

    impl Keyboard for Paper<'_> {
        fn press(&self, keycode: u16, times: usize, _: Duration) -> Result<(), Error> {
            let name = match keycode {
                keys::DELETE => "delete",
                keys::RETURN => "return",
                keys::TAB => "tab",
                keys::LEFT => "left",
                _ => "?",
            };
            self.note(format!("{name} x{times}"));
            Ok(())
        }

        fn type_text(&self, text: &str, _: Duration) -> Result<(), Error> {
            self.note(format!("type {text:?}"));
            Ok(())
        }

        fn paste(&self) -> Result<(), Error> {
            if self.broken {
                return Err(Error::NotTrusted);
            }
            assert!(self.clipboard.has_type(CONCEALED) && self.clipboard.has_type(TRANSIENT));
            self.note(format!("paste {:?}", self.clipboard.read_text().unwrap()));
            if self.interfere {
                self.clipboard.write_text("copied meanwhile", false).unwrap();
            }
            Ok(())
        }
    }

    const FAST: InjectOptions =
        InjectOptions { key_delay: Duration::ZERO, unicode_limit: 20, clipboard_restore_delay: Duration::ZERO };

    fn rendered(text: &str, cursor: Option<usize>) -> Rendered {
        Rendered { text: text.into(), cursor }
    }

    /// Runs an injection on paper with an empty clipboard.
    fn steps(rendered: &Rendered, delete: usize, delimiter: Option<Delimiter>) -> (InsertMethod, Vec<String>) {
        let clipboard = Pasteboard::unique();
        let paper = Paper::new(&clipboard);
        let method = paper.inject(rendered, Limits { delete, ..USUAL }, delimiter).unwrap();
        (method, paper.log.into_inner())
    }

    #[test]
    fn short_text_is_typed() {
        let (method, log) = steps(&rendered("Best, Paras", None), 4, None);
        assert_eq!(method, InsertMethod::Unicode);
        assert_eq!(log, ["delete x4", "type \"Best, Paras\""]);
        let (_, log) = steps(&rendered("text", None), 0, None);
        assert_eq!(log, ["type \"text\""], "nothing to delete when pasting from the launcher");
    }

    #[test]
    fn long_or_multi_line_text_is_pasted() {
        for text in ["a\nb", "a\tb", "exactly twenty chars"] {
            let (method, log) = steps(&rendered(text, None), 2, None);
            assert_eq!(method, InsertMethod::Clipboard);
            assert_eq!(log, ["delete x2".to_owned(), format!("paste {text:?}")]);
        }
        let (_, log) = steps(&rendered("a\r\nb\rc\n", None), 0, None);
        assert_eq!(log, ["paste \"a\\nb\\nc\\n\""], "line breaks of the Mac");
    }

    #[test]
    fn delimiters_come_back() {
        let text = rendered("Hi", None);
        assert_eq!(steps(&text, 5, Some(Delimiter::Char(' '))).1, ["delete x5", "type \"Hi \""]);
        assert_eq!(steps(&text, 5, Some(Delimiter::Enter)).1, ["delete x5", "type \"Hi\"", "return x1"]);
        assert_eq!(steps(&text, 5, Some(Delimiter::Tab)).1, ["delete x5", "type \"Hi\"", "tab x1"]);
        let text = rendered("a\nb", None);
        assert_eq!(steps(&text, 5, Some(Delimiter::Char('.'))).1, ["delete x5", "paste \"a\\nb.\""]);
        assert_eq!(steps(&text, 5, Some(Delimiter::Enter)).1, ["delete x5", "paste \"a\\nb\"", "return x1"]);
        // A snippet that renders to nothing still removes the keyword and keeps the delimiter.
        assert_eq!(steps(&rendered("", None), 5, Some(Delimiter::Char(' '))).1, ["delete x5", "type \" \""]);
        assert_eq!(steps(&rendered("", None), 4, None).1, ["delete x4"]);
    }

    #[test]
    fn the_caret_goes_back() {
        assert_eq!(steps(&rendered("<b></b>", Some(3)), 0, None).1, ["type \"<b></b>\"", "left x4"]);
        let (_, log) = steps(&rendered("<b></b>", Some(3)), 0, Some(Delimiter::Char(' ')));
        assert_eq!(log, ["type \"<b></b> \"", "left x5"]);
        let (_, log) = steps(&rendered("a\nb", Some(1)), 0, Some(Delimiter::Enter));
        assert_eq!(log, ["paste \"a\\nb\"", "return x1", "left x3"]);
        assert_eq!(steps(&rendered("end", Some(3)), 0, None).1, ["type \"end\""], "already there");
        // Many presses go out in batches.
        let (_, log) = steps(&rendered("0123456789012345678", Some(0)), 0, None);
        assert_eq!(log[1..], ["left x16", "left x3"]);
    }

    #[test]
    fn the_caret_moves_by_visible_characters() {
        assert_eq!(left_presses("ab", 0, None), 2);
        assert_eq!(left_presses("x👩‍👩‍👧é", 1, None), 2, "a family and a letter");
        assert_eq!(left_presses("❤️ e\u{301}", 0, None), 3);
        assert_eq!(left_presses("🇩🇪🇫🇷", 0, None), 2);
        assert_eq!(left_presses("a\r\nb", 0, None), 3);
        assert_eq!(left_presses("ab", 2, Some(Delimiter::Char(' '))), 1);
        assert_eq!(left_presses("ab", 99, None), 0);
    }

    #[test]
    fn the_clipboard_comes_back_whole() {
        let clipboard = Pasteboard::unique();
        clipboard.write(&[(HTML, b"<b>mine</b>".to_vec()), (UTF8_TEXT, b"mine".to_vec())]).unwrap();
        let paper = Paper::new(&clipboard);
        paper.inject(&rendered("a\nb", None), USUAL, None).unwrap();
        assert_eq!(clipboard.read_text().as_deref(), Some("mine"));
        assert_eq!(clipboard.read_data(HTML).as_deref(), Some(b"<b>mine</b>".as_slice()));
        assert!(!clipboard.has_type(CONCEALED) && !clipboard.has_type(TRANSIENT));
        assert!(clipboard.has_type(AUTO_GENERATED), "not a new copy for clipboard histories");
        // A second time: the marker doesn't pile up.
        paper.inject(&rendered("a\nb", None), USUAL, None).unwrap();
        assert_eq!(clipboard.types().iter().filter(|t| *t == AUTO_GENERATED).count(), 1);
        assert_eq!(clipboard.read_text().as_deref(), Some("mine"));
    }

    #[test]
    fn a_secret_on_the_clipboard_stays_marked() {
        let clipboard = Pasteboard::unique();
        clipboard.write_text("synthetic secret", true).unwrap();
        let paper = Paper::new(&clipboard);
        paper.inject(&rendered("a\nb", None), USUAL, None).unwrap();
        assert_eq!(clipboard.read_text().as_deref(), Some("synthetic secret"));
        assert!(clipboard.has_type(CONCEALED));
    }

    #[test]
    fn an_empty_clipboard_ends_up_empty() {
        let clipboard = Pasteboard::unique();
        let paper = Paper::new(&clipboard);
        paper.inject(&rendered("a\nb", None), USUAL, None).unwrap();
        assert_eq!(clipboard.read_text(), None);
    }

    #[test]
    fn failing_to_paste_restores_too() {
        let clipboard = Pasteboard::unique();
        clipboard.write_text("mine", false).unwrap();
        let paper = Paper { broken: true, ..Paper::new(&clipboard) };
        let result = paper.inject(&rendered("a\nb", Some(0)), USUAL, None);
        assert_eq!(result, Err(failed(Error::NotTrusted)));
        assert_eq!(clipboard.read_text().as_deref(), Some("mine"));
        assert!(paper.log.borrow().is_empty(), "and the caret stays where it is");
    }

    #[test]
    fn what_the_user_copies_meanwhile_wins() {
        let clipboard = Pasteboard::unique();
        clipboard.write_text("before", false).unwrap();
        let paper = Paper { interfere: true, ..Paper::new(&clipboard) };
        paper.inject(&rendered("a\nb", None), USUAL, None).unwrap();
        assert_eq!(clipboard.read_text().as_deref(), Some("copied meanwhile"));
    }

    #[test]
    fn a_clipboard_that_cannot_be_read_is_spared() {
        let clipboard = Pasteboard::unique();
        clipboard.write_text("private", false).unwrap();
        let paper = Paper::new(&clipboard);
        let limits = Limits { readable: false, ..USUAL };
        assert_eq!(paper.inject(&rendered(LONG, None), limits, None), Ok(InsertMethod::Unicode));
        assert_eq!(clipboard.read_text().as_deref(), Some("private"));
        // Line breaks have to be pasted. Without a copy there is nothing to put back.
        assert_eq!(paper.inject(&rendered("a\nb", None), limits, None), Ok(InsertMethod::Clipboard));
        assert_eq!(clipboard.read_text().as_deref(), Some("a\nb"));
        assert_eq!(*paper.log.borrow(), [format!("type {LONG:?}"), "paste \"a\\nb\"".to_owned()]);
    }

    /// Too long to be typed as a rule, but without line breaks.
    const LONG: &str = "long text on a single line";

    #[test]
    fn a_clipboard_too_large_to_keep_is_spared() {
        let clipboard = Pasteboard::unique();
        clipboard.write(&[(TIFF, vec![7; 5000]), (UTF8_TEXT, b"mine".to_vec())]).unwrap();
        let before = clipboard.change_count();
        let paper = Paper::new(&clipboard);
        let limits = Limits { max_bytes: 1000, ..USUAL };
        assert_eq!(paper.inject(&rendered(LONG, None), limits, None), Ok(InsertMethod::Unicode));
        assert_eq!(clipboard.change_count(), before, "not touched");
        assert_eq!(clipboard.read_data(TIFF), Some(vec![7; 5000]));
        // Line breaks have to be pasted. What could be kept comes back.
        assert_eq!(paper.inject(&rendered("a\nb", None), limits, None), Ok(InsertMethod::Clipboard));
        assert_eq!(clipboard.read_text().as_deref(), Some("mine"));
        assert_eq!(clipboard.read_data(TIFF), None);
        assert_eq!(*paper.log.borrow(), [format!("type {LONG:?}"), "paste \"a\\nb\"".to_owned()]);
        // The same when nothing of it fits.
        clipboard.write(&[(TIFF, vec![7; 5000])]).unwrap();
        assert_eq!(paper.inject(&rendered(LONG, None), limits, None), Ok(InsertMethod::Unicode));
        assert_eq!(clipboard.read_data(TIFF), Some(vec![7; 5000]));
    }

    #[test]
    fn a_secret_is_only_moved_if_it_has_to_be() {
        let clipboard = Pasteboard::unique();
        let count = clipboard.write_text("synthetic secret", true).unwrap();
        let paper = Paper::new(&clipboard);
        assert_eq!(paper.inject(&rendered(LONG, None), USUAL, None), Ok(InsertMethod::Unicode));
        assert_eq!(clipboard.change_count(), count);
        assert_eq!(*paper.log.borrow(), [format!("type {LONG:?}")]);
    }

    // --------------------------------------------------------------- the user goes somewhere else

    /// Runs an injection with "mine" on the clipboard and lets the user leave after some steps. The
    /// clipboard must be as before in any case. Returns the steps, and whether it was ever touched.
    fn leaving(after: usize, rendered: &Rendered, delimiter: Option<Delimiter>) -> (Injected, Vec<String>, bool) {
        let clipboard = Pasteboard::unique();
        let count = clipboard.write_text("mine", false).unwrap();
        let paper = Paper { leaves_after: Some(after), ..Paper::new(&clipboard) };
        let result = paper.inject(rendered, Limits { delete: 4, ..USUAL }, delimiter);
        assert_eq!(clipboard.read_text().as_deref(), Some("mine"));
        (result, paper.log.into_inner(), clipboard.change_count() != count)
    }

    #[test]
    fn nothing_goes_to_another_app() {
        let gone = || Err(SkipReason::ForegroundChanged);
        for text in ["short", "a\nb"] {
            // While waiting for our turn: not even the keyword is deleted.
            assert_eq!(leaving(0, &rendered(text, None), None), (gone(), vec![], false), "{text:?}");
            // While the clipboard is read, which can take seconds: no text, no Return, clipboard untouched.
            let (result, log, touched) = leaving(1, &rendered(text, Some(0)), Some(Delimiter::Enter));
            assert_eq!((result, log), (gone(), vec!["delete x4".to_owned()]), "{text:?}");
            assert!(!touched, "{text:?}");
        }
    }

    #[test]
    fn return_does_not_follow_into_another_app() {
        // The user leaves when the text has just arrived. It counts as inserted, but Return, Tab and
        // the arrows would do something elsewhere.
        for delimiter in [Delimiter::Enter, Delimiter::Tab] {
            let (result, log, touched) = leaving(2, &rendered("a\nb", Some(0)), Some(delimiter));
            assert_eq!(result, Ok(InsertMethod::Clipboard));
            assert_eq!(log, ["delete x4", "paste \"a\\nb\""]);
            assert!(touched, "and put back");
            let (result, log, touched) = leaving(2, &rendered("Hi", Some(0)), Some(delimiter));
            assert_eq!(result, Ok(InsertMethod::Unicode));
            assert_eq!(log, ["delete x4", "type \"Hi\""]);
            assert!(!touched);
        }
    }

    #[test]
    fn long_typing_stops_when_the_user_leaves() {
        let clipboard = Pasteboard::unique();
        let paper = Paper { leaves_after: Some(2), ..Paper::new(&clipboard) };
        let text = "x".repeat(PIECE * 5);
        let result = paper.inject(&rendered(&text, None), Limits { readable: false, ..USUAL }, None);
        assert_eq!(result, Err(SkipReason::ForegroundChanged));
        let piece = format!("type {:?}", "x".repeat(PIECE));
        assert_eq!(*paper.log.borrow(), [piece.clone(), piece]);
    }

    #[test]
    fn pieces_make_up_the_text() {
        assert_eq!(pieces("").count(), 0);
        assert_eq!(pieces("short").collect::<Vec<_>>(), ["short"]);
        assert_eq!(pieces(&"x".repeat(PIECE)).count(), 1);
        let family = "👩\u{200D}👩\u{200D}👧";
        let text = family.repeat(PIECE * 2 + 1);
        let all: Vec<&str> = pieces(&text).collect();
        assert_eq!(all, [family.repeat(PIECE), family.repeat(PIECE), family.to_owned()], "never cut in half");
    }
}
