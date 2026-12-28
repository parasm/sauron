//! The pasteboard behind a history: recording what is on it, and putting entries back.

use std::collections::VecDeque;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use sauron_mac::pasteboard::{FILE_URL, HTML, PNG, Pasteboard, RTF, ReadAccess, SOURCE, TIFF, URL, UTF8_TEXT};

use super::monitor::{Look, Monitor};
use super::paste::{App, Desk, LiveDesk, paste_into};
use crate::capture::{Captured, Content, MAX_IMAGE_BYTES, MAX_RICH_BYTES, RawCapture, RawImage, Rules, is_blank};
use crate::privacy::{is_app_excluded, private_type};
use crate::{Error, Result};

/// Private type on everything a history writes, so that the monitor can tell our writes apart. The
/// data is the entry's id.
const MARKER: &str = "io.github.parasm.sauron.clipboard-entry";
/// Sauron's bundle identifier, given as the source of [`copy_text`].
const SAURON_ID: &str = "io.github.parasm.sauron";
const SAURON: &str = "Sauron";
/// On content that arrived from the user's iPhone, iPad or another Mac. (AppKit's own name for it;
/// there is no documented one.)
const REMOTE: &str = "com.apple.is-remote-clipboard";
/// The source of such content.
const REMOTE_SOURCE: &str = "Universal Clipboard";

/// How long callers wait for a pasteboard that is busy, which it is while some app takes its time
/// to deliver what it copied, or macOS asks the user whether Sauron may read it.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

const ACCESS_NEEDED: &str = "macOS doesn't let Sauron read what you copy, so nothing is recorded. \
                             Allow Sauron under System Settings → Privacy & Security → Paste from Other Apps.";

/// What [`Board::poll`] saw last.
#[derive(Default)]
struct Seen {
    count: Option<i64>,
    /// The process in front, and its app. Looked up when it comes to the front: a password manager
    /// may be gone by the time its name is needed.
    front: Option<(i32, Option<App>)>,
    /// The apps that may have changed the content, the most likely first: those in front just
    /// before and just after the change, since between two polls the user can copy and switch to
    /// another app. For a burst of changes, those of all of them.
    origin: Vec<App>,
    /// The content has been dealt with, so the next change isn't part of the same burst.
    done: bool,
}

/// A pasteboard and the apps around it.
pub(crate) struct Board {
    /// `None` when detached.
    pasteboard: Option<Arc<Pasteboard>>,
    is_general: bool,
    desk: Box<dyn Desk>,
    seen: Mutex<Seen>,
    /// The change count after our last write.
    own: AtomicI64,
    blocked: AtomicBool,
}

impl Board {
    fn new(pasteboard: Option<Pasteboard>, is_general: bool, desk: Box<dyn Desk>) -> Self {
        Self {
            pasteboard: pasteboard.map(Arc::new),
            is_general,
            desk,
            seen: Mutex::default(),
            own: AtomicI64::new(-1),
            blocked: AtomicBool::new(false),
        }
    }

    /// The user's clipboard.
    pub fn general() -> Self {
        Self::new(Some(Pasteboard::general()), true, Box::new(LiveDesk))
    }

    /// No pasteboard at all: nothing is read, and copying is refused.
    pub fn detached() -> Self {
        Self::new(None, false, Box::new(LiveDesk))
    }

    /// Something the user should know, if recording doesn't work.
    pub fn notice(&self) -> Option<&'static str> {
        self.blocked.load(Ordering::Relaxed).then_some(ACCESS_NEEDED)
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts the monitor. It calls `on_change` for the content there is now (with `true`) and
    /// after each change.
    pub fn watch(self: &Arc<Self>, mut on_change: impl FnMut(bool) -> bool + Send + 'static) -> Result<Monitor> {
        let (board, poll) = (self.clone(), self.clone());
        let monitor = Monitor::spawn(
            move || poll.poll(),
            move |Look { initial, last }| {
                let again = on_change(initial);
                // An emptied clipboard may stay empty. When the monitor gives up on it, the burst is
                // over, too: those apps have nothing to do with what is copied next.
                board.seen().done = !again || last;
                again
            },
        )?;
        monitor.poke();
        Ok(monitor)
    }

    /// The change count. Also remembers who is in front, to know who copied.
    fn poll(&self) -> i64 {
        let count = self.pasteboard.as_ref().map_or(0, |p| p.change_count());
        let pid = self.desk.front();
        let mut seen = self.seen();
        let before = seen.front.as_ref().and_then(|(_, app)| app.clone());
        // An app that is just starting may not have a name yet.
        if !matches!(&seen.front, Some((known, Some(_))) if Some(*known) == pid) {
            seen.front = pid.map(|pid| (pid, self.desk.app(pid)));
        }
        if seen.count != Some(count) {
            let mut origin = Vec::new();
            // Who copied what was there before the first look is unknown.
            if seen.count.is_some() {
                let now = seen.front.as_ref().and_then(|(_, app)| app.clone());
                origin.extend([before, now].into_iter().flatten());
            }
            if !std::mem::take(&mut seen.done) {
                origin.append(&mut seen.origin);
            }
            seen.origin = origin;
            seen.count = Some(count);
        }
        count
    }

    /// Looks at the pasteboard and takes what may be recorded. Only the types that are used are
    /// read: apps may have to compute the others first. `initial` content is what was there when
    /// the monitor started.
    pub fn capture(&self, rules: &Rules, initial: bool) -> Captured {
        let Some(p) = &self.pasteboard else { return Captured::Nothing };
        let count = p.change_count();
        if self.seen().count != Some(count) {
            // Newer than the last poll, so it isn't known yet who copied it. The next poll finds out.
            return Captured::Unsettled;
        }
        if count == self.own.load(Ordering::Acquire) || (self.is_general && is_ignored(count)) {
            return Captured::Nothing;
        }
        // Checking the access and the types is always allowed and never makes macOS ask.
        let blocked = match p.read_access() {
            ReadAccess::Allowed => false,
            // The first read makes macOS ask, and puts Sauron on the list in System Settings. That
            // is acceptable when the user copies something, but not at start-up.
            ReadAccess::Default if initial => return Captured::Nothing,
            ReadAccess::Default => false,
            // Asking about every single copy would be unbearable.
            ReadAccess::Asks | ReadAccess::Denied => true,
        };
        if self.blocked.swap(blocked, Ordering::Relaxed) != blocked && blocked {
            log::warn!("clipboard: macOS doesn't allow reading the clipboard; not recording");
        }
        if blocked {
            return Captured::Nothing;
        }
        let types = p.types();
        if types.is_empty() {
            return Captured::Unsettled;
        }
        let has = |uti: &str| types.iter().any(|t| t == uti);
        if has(MARKER) {
            return Captured::Nothing; // Our own write (the change count lost a race).
        }
        if let Some(private) = private_type(&types) {
            log::debug!("clipboard: skipped private content ({private})");
            return Captured::Nothing;
        }
        let sources = self.sources(p, &types);
        for app in &sources {
            let id = app.bundle_id.as_deref();
            if [Some(app.name.as_str()), id].into_iter().flatten().any(|n| is_app_excluded(n, &rules.excluded_apps)) {
                log::debug!("clipboard: skipped content from excluded app {}", app.name);
                return Captured::Nothing;
            }
        }
        let source_app = sources.into_iter().next().map(|a| a.name);
        let mut raw = read_raw(p, &types, rules);
        raw.source_app = source_app;
        raw.seed = initial;

        // The content may have been replaced, or marked as private, while it was read.
        let after = p.types();
        if p.change_count() != count {
            return Captured::Nothing; // The monitor sees that as the next change.
        }
        if private_type(&after).is_some() {
            log::debug!("clipboard: skipped content that was marked private late");
            return Captured::Nothing;
        }
        if after.len() > types.len() {
            return Captured::Unsettled;
        }
        Captured::Content(raw)
    }

    /// The apps the content may come from, the most likely first.
    fn sources(&self, p: &Pasteboard, types: &[String]) -> Vec<App> {
        let mut sources = Vec::new();
        if types.iter().any(|t| t == SOURCE)
            && let Some(id) = p.read_data(SOURCE).and_then(|d| String::from_utf8(d).ok())
            && let id = id.trim()
            && !id.is_empty()
        {
            let name = if id.eq_ignore_ascii_case(SAURON_ID) { SAURON.to_owned() } else { self.desk.name_of(id) };
            sources.push(App { name, bundle_id: Some(id.to_owned()) });
        }
        if types.iter().any(|t| t == REMOTE) {
            // Copied on another device. Whoever is in front here has nothing to do with it.
            sources.push(App { name: REMOTE_SOURCE.to_owned(), bundle_id: None });
            return sources;
        }
        sources.extend(self.seen().origin.iter().cloned());
        sources
    }

    /// Replaces the pasteboard's content with that of the entry `id`.
    pub fn write(&self, id: u64, content: &Content) -> Result<()> {
        let p = self.pasteboard.as_ref().ok_or(Error::Detached)?;
        let mark = (MARKER, id.to_string().into_bytes());
        let mut items: Vec<Vec<(&str, Vec<u8>)>> = match content {
            // The preferred type first.
            Content::Text(payload) => {
                let mut item = Vec::new();
                item.extend(payload.rtf.iter().map(|rtf| (RTF, rtf.clone())));
                item.extend(payload.html.iter().map(|html| (HTML, html.clone())));
                item.push((UTF8_TEXT, payload.text.clone().into_bytes()));
                vec![item]
            }
            // macOS offers a PNG as TIFF, too, for the apps that want that.
            Content::Image(png) => vec![vec![(PNG, png.clone())]],
            Content::Files { paths, plain_text: true } => vec![vec![(UTF8_TEXT, path_list(paths).into_bytes())]],
            // One item per file. Text fields and the Terminal get the path.
            Content::Files { paths, plain_text: false } => paths
                .iter()
                .map(|path| {
                    let url = file_url(path).ok_or(Error::Corrupt("a file without a full path"))?;
                    Ok(vec![(FILE_URL, url.into_bytes()), (UTF8_TEXT, path_list(&[path]).into_bytes())])
                })
                .collect::<Result<_>>()?,
        };
        items.first_mut().ok_or(Error::Corrupt("an entry without content"))?.push(mark);
        wait_until_free(p)?;
        let count = p.write_all(&items)?;
        self.own.store(count, Ordering::Release);
        Ok(())
    }

    /// Whether [`paste`](Self::paste) into this window can work, as far as that is known before
    /// trying. Doesn't look at the permission.
    pub fn check_target(&self, target: Option<isize>) -> Result<()> {
        if self.pasteboard.is_none() {
            return Err(Error::Detached);
        }
        match target {
            Some(handle) if self.desk.owner(handle).is_none() => Err(Error::InvalidWindow),
            _ => Ok(()),
        }
    }

    /// Pressing ⌘V in another app needs the Accessibility permission.
    pub fn check_permission(&self) -> Result<()> {
        if self.desk.may_press_keys() { Ok(()) } else { Err(Error::PasteNotAllowed) }
    }

    /// Pastes what is on the pasteboard into the target. Blocks; for a worker thread.
    pub fn paste(&self, target: Option<isize>) -> Result<()> {
        paste_into(&*self.desk, target)
    }
}

/// Reads the types we care about: files, else text with its formatting, else an image, else a link.
fn read_raw(p: &Pasteboard, types: &[String], rules: &Rules) -> RawCapture {
    let has = |uti: &str| types.iter().any(|t| t == uti);
    let mut raw = RawCapture { at: Some(SystemTime::now()), ..Default::default() };
    // Content of another device is fetched over the air the moment it is read. Text is quick;
    // files and pictures wait until the user really pastes them.
    let remote = has(REMOTE);
    if has(FILE_URL) && !remote {
        raw.files = p.read_file_urls();
        let count = raw.files.len();
        // The index is JSON, which has no way to write other names.
        raw.files.retain(|f| f.to_str().is_some());
        if raw.files.len() < count {
            log::warn!("clipboard: left out {} files whose names aren't UTF-8", count - raw.files.len());
        }
        if !raw.files.is_empty() {
            return raw;
        }
    }
    let link = || if has(URL) { p.read_data(URL).and_then(|d| String::from_utf8(d).ok()) } else { None };
    if has(UTF8_TEXT) {
        raw.text = p.read_text().filter(|t| !is_blank(t));
    }
    // Text wins over a picture, which may just show that text, as with spreadsheet cells. But
    // Safari 18 puts the address of a copied picture next to it, both as text and as a link.
    let is_picture = || match &raw.text {
        Some(text) => link().is_some_and(|url| url.trim() == text.trim()),
        None => true,
    };
    if !remote && (has(PNG) || has(TIFF)) && is_picture() {
        let read = |uti| if has(uti) { p.read_data(uti).filter(|b| b.len() <= MAX_IMAGE_BYTES) } else { None };
        // macOS offers other formats, such as JPEG, as TIFF.
        raw.image = read(PNG).map(RawImage::Png).or_else(|| read(TIFF).map(RawImage::Tiff));
        if raw.image.is_some() {
            raw.text = None;
            return raw;
        }
    }
    if raw.text.is_none() {
        raw.text = link();
    }
    if let Some(text) = &raw.text
        && rules.wants_formatting(text)
        && !remote
    {
        let read = |uti| if has(uti) { p.read_data(uti).filter(|b| b.len() <= MAX_RICH_BYTES) } else { None };
        (raw.html, raw.rtf) = (read(HTML), read(RTF));
    }
    raw
}

fn path_list(paths: &[impl AsRef<Path>]) -> String {
    paths.iter().map(|p| p.as_ref().display().to_string()).collect::<Vec<_>>().join("\n")
}

/// `file:///Users/me/a%20b.txt`; `None` for relative paths. (`Pasteboard::write_file_urls` has the
/// same, but can't add our marker and the path as text.)
fn file_url(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let mut url = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'/' | b'-' | b'.' | b'_' | b'~' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => url.push(byte as char),
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    Some(url)
}

/// Runs `f` on a thread of its own and waits for the result, but not for ever.
fn within<R: Send + 'static>(timeout: Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("sauron-clipboard-access".into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .ok()?;
    rx.recv_timeout(timeout).ok()
}

/// All pasteboard operations of the process take turns, and one that waits for another app holds
/// up the rest. This asks for something harmless first, so that the caller (often the UI
/// thread) doesn't hang with it.
fn wait_until_free(p: &Arc<Pasteboard>) -> Result<()> {
    let p = p.clone();
    within(BUSY_TIMEOUT, move || p.change_count()).map(|_| ()).ok_or(Error::ClipboardBusy)
}

/// Change counts that aren't worth recording, see [`ignore_change`].
static IGNORED: Mutex<VecDeque<i64>> = Mutex::new(VecDeque::new());

/// More than anybody needs at a time.
const MAX_IGNORED: usize = 32;

fn is_ignored(count: i64) -> bool {
    IGNORED.lock().unwrap_or_else(|p| p.into_inner()).contains(&count)
}

/// Tells the running history not to record the clipboard content with this change count.
///
/// For features that borrow the clipboard for a moment and then put the user's content back:
/// `sauron_mac::pasteboard::Pasteboard` returns the change count of everything it writes, that of
/// `restore` included. Without this, the restored content would look newly copied. Call it at once
/// after the change; the monitor leaves about 60 ms.
pub fn ignore_change(change_count: i64) {
    let mut ignored = IGNORED.lock().unwrap_or_else(|p| p.into_inner());
    ignored.push_back(change_count);
    while ignored.len() > MAX_IGNORED {
        ignored.pop_front();
    }
}

/// Puts `text` on the clipboard, replacing its content.
///
/// With `exclude_from_history` the content is marked (see <https://nspasteboard.org>) so that
/// clipboard managers, this crate included, do not record it; use it for passwords and other
/// secrets. Fails with [`Error::ClipboardBusy`] when another app keeps the clipboard waiting for
/// more than a second.
///
/// This is a plain write: with `exclude_from_history == false` the running history records it
/// like any other copy (source app: Sauron).
pub fn copy_text(text: &str, exclude_from_history: bool) -> Result<()> {
    write_text(&Arc::new(Pasteboard::general()), text, exclude_from_history)
}

fn write_text(p: &Arc<Pasteboard>, text: &str, exclude_from_history: bool) -> Result<()> {
    wait_until_free(p)?;
    if exclude_from_history {
        p.write_text(text, true)?;
    } else {
        p.write(&[(UTF8_TEXT, text.as_bytes().to_vec()), (SOURCE, SAURON_ID.as_bytes().to_vec())])?;
    }
    Ok(())
}

/// The clipboard's current text, or `None` when there is none, macOS doesn't let Sauron read it, or
/// the app that copied it doesn't deliver it within a second.
///
/// Where the user has macOS ask about clipboard access, this can bring up the question, so
/// call it only for something the user just asked for.
pub fn read_text() -> Option<String> {
    within(BUSY_TIMEOUT, || Pasteboard::general().read_text())?
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::persist::Payload;

    pub const EDITOR: i32 = 501;
    pub const BROWSER: i32 = 502;
    pub const PASSWORDS: i32 = 503;
    /// Rich text with its pictures. Not read, only to be ignored properly.
    const RTFD: &str = "com.apple.flat-rtfd";
    /// Larger than any process id macOS gives out.
    pub const GONE: i32 = 9_999_999;

    #[derive(Default)]
    pub struct FakeState {
        pub front: Option<i32>,
        pub activation_fails: bool,
        pub no_permission: bool,
        /// This app has quit.
        pub gone: Option<i32>,
        log: Vec<String>,
    }

    /// Three apps that exist only here. Clones share their state.
    #[derive(Clone, Default)]
    pub struct FakeDesk(Arc<Mutex<FakeState>>);

    impl FakeDesk {
        pub fn with<R>(&self, f: impl FnOnce(&mut FakeState) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }

        pub fn set_front(&self, pid: Option<i32>) {
            self.with(|s| s.front = pid);
        }

        /// What was asked of the desk.
        pub fn log(&self) -> Vec<String> {
            self.with(|s| s.log.clone())
        }
    }

    impl Desk for FakeDesk {
        fn front(&self) -> Option<i32> {
            self.with(|s| s.front)
        }

        fn app(&self, pid: i32) -> Option<App> {
            let (name, id) = match pid {
                _ if self.with(|s| s.gone) == Some(pid) => return None,
                EDITOR => ("TextEdit", "com.apple.TextEdit"),
                BROWSER => ("Google Chrome", "com.google.Chrome"),
                PASSWORDS => ("Passwords", "com.apple.Passwords"),
                _ => return None,
            };
            Some(App { name: name.into(), bundle_id: Some(id.into()) })
        }

        fn name_of(&self, bundle_id: &str) -> String {
            let known = [EDITOR, BROWSER, PASSWORDS].into_iter().filter_map(|pid| self.app(pid));
            known
                .into_iter()
                .find(|a| a.bundle_id.as_deref() == Some(bundle_id))
                .map_or_else(|| bundle_id.to_owned(), |a| a.name)
        }

        fn may_press_keys(&self) -> bool {
            self.with(|s| !s.no_permission)
        }

        /// Window handles are the process ids.
        fn owner(&self, handle: isize) -> Option<i32> {
            let pid = handle.unsigned_abs() as i32;
            self.app(pid).map(|_| pid)
        }

        fn activate(&self, handle: isize) -> sauron_mac::Result<()> {
            self.with(|s| {
                s.log.push(format!("activate {handle}"));
                if s.activation_fails {
                    return Err(sauron_mac::Error::Timeout);
                }
                s.front = Some(handle.unsigned_abs() as i32);
                Ok(())
            })
        }

        fn wait_for_modifiers_up(&self, _timeout: Duration) -> bool {
            self.with(|s| s.log.push("modifiers".into()));
            true
        }

        fn press_cmd_v(&self) -> sauron_mac::Result<()> {
            self.with(|s| s.log.push(format!("cmd-v to {}", s.front.unwrap_or(0))));
            Ok(())
        }
    }

    /// A private pasteboard. macOS names those after the time since the start of the Mac, in ticks of
    /// 1/24 µs, so two processes can get the same one. Taking turns prevents that among the
    /// processes that run these tests.
    fn unique_pasteboard() -> Pasteboard {
        let turn = std::fs::File::create(std::env::temp_dir().join("sauron-clipboard-test.lock")).unwrap();
        turn.lock().unwrap();
        Pasteboard::unique()
    }

    /// A board on a private pasteboard that nobody else knows, which is also returned to play the
    /// part of other apps.
    pub fn test_board(desk: &FakeDesk) -> (Arc<Board>, Arc<Pasteboard>) {
        let board = Board::new(Some(unique_pasteboard()), false, Box::new(desk.clone()));
        let pasteboard = board.pasteboard.clone().unwrap();
        (Arc::new(board), pasteboard)
    }

    fn rules() -> Rules {
        let excluded_apps = crate::DEFAULT_EXCLUDED_APPS.iter().map(|a| a.to_string()).collect();
        Rules { excluded_apps, max_text_bytes: 1000 }
    }

    fn text(s: &str) -> (&'static str, Vec<u8>) {
        (UTF8_TEXT, s.as_bytes().to_vec())
    }

    /// An editor in front, as it is while the user copies something there.
    fn setup() -> (FakeDesk, Arc<Board>, Arc<Pasteboard>) {
        let desk = FakeDesk::default();
        desk.set_front(Some(EDITOR));
        let (board, p) = test_board(&desk);
        board.poll();
        (desk, board, p)
    }

    /// What is recorded of the current content, seen by the next poll.
    fn capture(board: &Board) -> Option<RawCapture> {
        board.poll();
        let captured = board.capture(&rules(), false);
        board.seen().done = true;
        match captured {
            Captured::Content(raw) => Some(raw),
            Captured::Nothing => None,
            Captured::Unsettled => panic!("unsettled"),
        }
    }

    #[test]
    fn captures_text_with_formatting() {
        let (_desk, board, p) = setup();
        p.write(&[(RTF, b"{\\rtf1 hi}".to_vec()), (HTML, b"<b>hi</b>".to_vec()), text("hi")]).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!(raw.text.as_deref(), Some("hi"));
        assert_eq!(raw.html.as_deref(), Some(b"<b>hi</b>".as_slice()));
        assert_eq!(raw.rtf.as_deref(), Some(b"{\\rtf1 hi}".as_slice()));
        assert_eq!(raw.source_app.as_deref(), Some("TextEdit"));
        assert!(raw.image.is_none() && raw.files.is_empty() && !raw.seed && raw.at.is_some());

        // Formatting isn't even read when the text will be cut.
        p.write(&[(HTML, b"<b>x</b>".to_vec()), text(&"x".repeat(1001))]).unwrap();
        let raw = capture(&board).unwrap();
        assert!(raw.html.is_none() && raw.text.is_some());
    }

    #[test]
    fn captures_links_without_text() {
        let (_desk, board, p) = setup();
        p.write(&[(URL, b"https://example.com/a".to_vec())]).unwrap();
        assert_eq!(capture(&board).unwrap().text.as_deref(), Some("https://example.com/a"));
    }

    #[test]
    fn captures_images() {
        let (_desk, board, p) = setup();
        let img = crate::imaging::Rgba { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 0, 0, 255] };
        let png = crate::imaging::encode_png(&img).unwrap();
        p.write(&[(PNG, png.clone())]).unwrap();
        assert!(matches!(capture(&board).unwrap().image, Some(RawImage::Png(d)) if d == png));
        // macOS makes a TIFF of it for apps that want one: that is what most of them copy.
        let tiff = p.read_data(TIFF).unwrap();
        p.write(&[(TIFF, tiff.clone())]).unwrap();
        let raw = capture(&board).unwrap();
        assert!(matches!(&raw.image, Some(RawImage::Tiff(d)) if *d == tiff));
        let built = crate::capture::build(raw, 1000).unwrap();
        assert_eq!(built.rec.image.map(|m| (m.width, m.height)), Some((2, 1)));
        // Text wins, and then the picture isn't read.
        p.write(&[(PNG, png), text("cells")]).unwrap();
        assert!(capture(&board).unwrap().image.is_none());
    }

    /// Safari 18 puts the address next to the picture, as a link and as text.
    #[test]
    fn copied_web_images_are_images() {
        const PAGE: &str = "https://example.com/café.jpg";
        let (_desk, board, p) = setup();
        let link = || (URL, PAGE.as_bytes().to_vec());
        let name = || ("public.url-name", b"caf\xC3\xA9.jpg".to_vec());
        p.write(&[(TIFF, vec![1, 2, 3]), link(), name(), text(PAGE), (RTFD, vec![4])]).unwrap();
        let raw = capture(&board).unwrap();
        assert!(matches!(&raw.image, Some(RawImage::Tiff(d)) if *d == [1, 2, 3]));
        assert_eq!((raw.text, raw.html, raw.rtf), (None, None, None), "text would win");
        p.write(&[(PNG, vec![1, 2, 3]), link()]).unwrap();
        assert!(matches!(capture(&board).unwrap().image, Some(RawImage::Png(_))), "without the text");

        // Any other text next to a link and a picture is what the user copied.
        p.write(&[(TIFF, vec![1, 2, 3]), link(), text("Our café")]).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!((raw.text.as_deref(), raw.image.is_some()), (Some("Our café"), false));
        // A cell with an address in it, copied from a spreadsheet, isn't a link to the system.
        p.write(&[(TIFF, vec![1, 2, 3]), text(PAGE)]).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!((raw.text.as_deref(), raw.image.is_some()), (Some(PAGE), false));
        // From another device, the picture would have to be transferred.
        p.write(&[(TIFF, vec![1, 2, 3]), link(), text(PAGE), (REMOTE, Vec::new())]).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!((raw.text.as_deref(), raw.image.is_some()), (Some(PAGE), false));
    }

    /// Text views stand a U+FFFC in for each picture in the text.
    #[test]
    fn placeholders_of_pictures_are_not_text() {
        let (_desk, board, p) = setup();
        // What TextEdit copies when only a picture is selected.
        p.write(&[(RTFD, vec![1]), (RTF, b"{\\rtf1}".to_vec()), text("\u{FFFC}")]).unwrap();
        let raw = capture(&board).unwrap();
        assert!(raw.text.is_none() && raw.rtf.is_none() && raw.image.is_none());
        assert!(crate::capture::build(raw, 1000).is_none(), "nothing to record");
        // A picture that is there as such gets its chance, and so does a link.
        p.write(&[(PNG, vec![1, 2, 3]), text(" \u{FFFC}\n\u{FFFC}")]).unwrap();
        assert!(capture(&board).unwrap().image.is_some());
        p.write(&[(URL, b"https://example.com/a".to_vec()), text("\u{FFFC}")]).unwrap();
        assert_eq!(capture(&board).unwrap().text.as_deref(), Some("https://example.com/a"));
        p.write(&[text("a \u{FFFC} b")]).unwrap();
        assert_eq!(capture(&board).unwrap().text.as_deref(), Some("a \u{FFFC} b"), "real text is left as it is");
    }

    #[test]
    fn captures_files() {
        let (_desk, board, p) = setup();
        let files = [
            vec![(FILE_URL, b"file:///tmp/a%20b".to_vec()), text("a b"), (PNG, vec![1])],
            vec![(FILE_URL, b"file:///tmp/c".to_vec())],
        ];
        p.write_all(&files).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!(raw.files, [Path::new("/tmp/a b"), Path::new("/tmp/c")]);
        assert!(raw.text.is_none() && raw.image.is_none(), "the names and the icon aren't read");
    }

    #[test]
    fn private_content_is_not_read() {
        let (_desk, board, p) = setup();
        for mark in ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType", "com.agilebits.onepassword"] {
            p.write(&[text("synthetic secret"), (mark, Vec::new())]).unwrap();
            assert!(capture(&board).is_none(), "{mark}");
        }
        write_text(&p, "synthetic secret", true).unwrap();
        assert_eq!(p.read_text().as_deref(), Some("synthetic secret"));
        assert!(capture(&board).is_none());
    }

    #[test]
    fn excluded_apps_by_front_and_by_source() {
        let (desk, board, p) = setup();
        desk.set_front(Some(PASSWORDS));
        p.write(&[text("synthetic secret")]).unwrap();
        assert!(capture(&board).is_none());

        // Copied, then switched to another app before the monitor looked.
        board.poll();
        p.write(&[text("synthetic secret")]).unwrap();
        desk.set_front(Some(BROWSER));
        assert!(capture(&board).is_none(), "the app that was in front before counts");
        p.write(&[text("ordinary")]).unwrap();
        assert_eq!(capture(&board).unwrap().source_app.as_deref(), Some("Google Chrome"));

        // Copied, then quit.
        desk.set_front(Some(PASSWORDS));
        board.poll();
        p.write(&[text("synthetic secret")]).unwrap();
        desk.with(|s| (s.front, s.gone) = (Some(BROWSER), Some(PASSWORDS)));
        assert!(capture(&board).is_none(), "known although it is gone");
        desk.with(|s| s.gone = None);

        // Several changes in a row, with the first app gone from the front.
        desk.set_front(Some(PASSWORDS));
        board.poll();
        p.write(&[text("synthetic")]).unwrap();
        board.poll();
        desk.set_front(Some(EDITOR));
        board.poll();
        p.write(&[text("synthetic secret")]).unwrap();
        assert!(capture(&board).is_none(), "a burst has all its apps as sources");

        p.write(&[text("synthetic secret"), (SOURCE, b"com.apple.Passwords".to_vec())]).unwrap();
        assert!(capture(&board).is_none(), "the source counts, whoever is in front");
    }

    /// Content that came after the last poll must not be taken for that of the app in front then.
    #[test]
    fn content_the_monitor_has_not_seen_yet_waits() {
        let (desk, board, p) = setup();
        p.write(&[text("ordinary")]).unwrap();
        board.poll();
        desk.set_front(Some(PASSWORDS));
        p.write(&[text("synthetic secret")]).unwrap();
        assert!(matches!(board.capture(&rules(), false), Captured::Unsettled));
        assert!(capture(&board).is_none(), "the next look knows who it was");
    }

    /// The real monitor on a private pasteboard. A password manager empties the clipboard while it
    /// is in front, and nothing else is copied for a while.
    #[test]
    fn an_emptied_clipboard_does_not_affect_the_next_copy() {
        let (desk, board, p) = setup();
        p.write(&[text("before")]).unwrap();
        let looks = Arc::new(Mutex::new(Vec::new()));
        let _monitor = board
            .watch({
                let (board, looks) = (board.clone(), looks.clone());
                move |initial| {
                    let captured = board.capture(&rules(), initial);
                    let again = matches!(captured, Captured::Unsettled);
                    looks.lock().unwrap().push(captured);
                    again
                }
            })
            .unwrap();
        let wait_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let count = || looks.lock().unwrap().len();
        wait_until("the content at the start", &|| count() == 1);

        desk.set_front(Some(PASSWORDS));
        p.clear();
        wait_until("all attempts", &|| count() == 1 + crate::mac::monitor::ATTEMPTS as usize);
        desk.set_front(Some(EDITOR));
        wait_until("a poll", &|| board.seen().front.as_ref().is_some_and(|(pid, _)| *pid == EDITOR));

        p.write(&[text("ordinary")]).unwrap();
        wait_until("the copy", &|| count() == 2 + crate::mac::monitor::ATTEMPTS as usize);
        let last = looks.lock().unwrap().pop();
        let Some(Captured::Content(raw)) = last else { panic!("not recorded: {last:?}") };
        assert_eq!((raw.text.as_deref(), raw.source_app.as_deref()), (Some("ordinary"), Some("TextEdit")));
    }

    #[test]
    fn sources_by_name() {
        let (_desk, board, p) = setup();
        p.write(&[text("a"), (SOURCE, b"com.google.Chrome".to_vec())]).unwrap();
        assert_eq!(capture(&board).unwrap().source_app.as_deref(), Some("Google Chrome"));
        write_text(&p, "a", false).unwrap();
        assert_eq!(capture(&board).unwrap().source_app.as_deref(), Some("Sauron"));
        p.write(&[text("a"), (SOURCE, vec![0xFF])]).unwrap();
        assert_eq!(capture(&board).unwrap().source_app.as_deref(), Some("TextEdit"), "nonsense is ignored");
    }

    #[test]
    fn content_from_another_device() {
        let (desk, board, p) = setup();
        desk.set_front(Some(PASSWORDS));
        p.write(&[text("from the phone"), (HTML, b"<b>x</b>".to_vec()), (REMOTE, Vec::new())]).unwrap();
        let raw = capture(&board).unwrap();
        assert_eq!(raw.source_app.as_deref(), Some("Universal Clipboard"));
        assert_eq!((raw.text.as_deref(), raw.html), (Some("from the phone"), None));
        // A picture would have to be transferred first.
        p.write(&[(PNG, vec![1, 2, 3]), (REMOTE, Vec::new())]).unwrap();
        assert!(capture(&board).unwrap().image.is_none());
        let mut rules = rules();
        rules.excluded_apps.push("universal clipboard".into());
        assert!(matches!(board.capture(&rules, false), Captured::Nothing), "can be turned off like an app");
    }

    #[test]
    fn initial_content_has_no_known_source() {
        let desk = FakeDesk::default();
        desk.set_front(Some(EDITOR));
        let (board, p) = test_board(&desk);
        p.write(&[text("before")]).unwrap();
        board.poll();
        let Captured::Content(raw) = board.capture(&rules(), true) else { panic!() };
        assert_eq!((raw.seed, raw.source_app), (true, None));
    }

    #[test]
    fn an_empty_pasteboard_may_still_be_filled() {
        let (_desk, board, p) = setup();
        p.clear();
        board.poll();
        assert!(matches!(board.capture(&rules(), false), Captured::Unsettled));
    }

    #[test]
    fn writes_are_complete_and_not_recorded_again() {
        let (_desk, board, p) = setup();
        let all = Payload { text: "hi".into(), html: Some(b"<b>hi</b>".to_vec()), rtf: Some(b"{\\rtf1 hi}".to_vec()) };
        board.write(7, &Content::Text(all)).unwrap();
        assert_eq!(p.read_text().as_deref(), Some("hi"));
        assert_eq!(p.read_data(HTML).as_deref(), Some(b"<b>hi</b>".as_slice()));
        assert_eq!(p.read_data(RTF).as_deref(), Some(b"{\\rtf1 hi}".as_slice()));
        assert_eq!(p.read_data(MARKER).as_deref(), Some(b"7".as_slice()));
        assert!(capture(&board).is_none(), "known by its change count");
        board.own.store(-1, Ordering::Relaxed);
        assert!(capture(&board).is_none(), "known by its marker");

        board.write(8, &Content::Text(Payload { text: "plain".into(), ..Default::default() })).unwrap();
        assert!(!p.has_type(HTML) && !p.has_type(RTF));

        let png =
            crate::imaging::encode_png(&crate::imaging::Rgba { width: 1, height: 1, pixels: vec![9; 4] }).unwrap();
        board.write(9, &Content::Image(png.clone())).unwrap();
        assert_eq!(p.read_data(PNG).as_ref(), Some(&png));
        assert!(p.read_data(TIFF).is_some_and(|t| sauron_mac::image::decode(&t, 1).is_some()), "macOS converts");
        assert!(capture(&board).is_none());
    }

    #[test]
    fn writes_files_with_their_paths_as_text() {
        let (_desk, board, p) = setup();
        let paths: Vec<_> = ["/tmp/a b & 100% #1?.txt", "/tmp/ünï 😀"].map(std::path::PathBuf::from).to_vec();
        board.write(1, &Content::Files { paths: paths.clone(), plain_text: false }).unwrap();
        assert_eq!(p.read_file_urls(), paths);
        assert_eq!(p.read_text().as_deref(), Some("/tmp/a b & 100% #1?.txt\n/tmp/ünï 😀"));
        assert!(p.has_type(MARKER));
        board.write(1, &Content::Files { paths: paths.clone(), plain_text: true }).unwrap();
        assert!(p.read_file_urls().is_empty());
        assert_eq!(p.read_text().as_deref(), Some("/tmp/a b & 100% #1?.txt\n/tmp/ünï 😀"));

        // Nothing sensible to write: the old content stays.
        for paths in [Vec::new(), vec!["relative".into()]] {
            assert!(board.write(1, &Content::Files { paths, plain_text: false }).is_err());
        }
        assert!(p.read_text().is_some());
    }

    #[test]
    fn a_detached_board_does_nothing() {
        let board = Board::detached();
        assert!(matches!(board.capture(&rules(), false), Captured::Nothing));
        assert!(matches!(board.write(1, &Content::Image(Vec::new())), Err(Error::Detached)));
        assert!(matches!(board.check_target(None), Err(Error::Detached)));
        assert_eq!(board.notice(), None);
    }

    #[test]
    fn busy_operations_are_not_waited_for() {
        let t = std::time::Instant::now();
        let (release, hang) = channel::<()>();
        assert_eq!(within(Duration::from_millis(50), move || hang.recv().is_ok()), None);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(release);
        assert_eq!(within(Duration::from_secs(5), || 7), Some(7));
    }

    #[test]
    fn ignored_changes() {
        // Far away from any real change count, in case other tests look at the list one day.
        const BASE: i64 = 1 << 40;
        assert!(!is_ignored(BASE));
        for i in 0..=MAX_IGNORED as i64 {
            ignore_change(BASE + i);
        }
        assert!(!is_ignored(BASE), "only the latest are remembered");
        assert!(is_ignored(BASE + 1) && is_ignored(BASE + MAX_IGNORED as i64));
    }

    #[test]
    fn urls() {
        assert_eq!(file_url(Path::new("/a b/ü#?.txt")).as_deref(), Some("file:///a%20b/%C3%BC%23%3F.txt"));
        assert_eq!(file_url(Path::new("a")), None);
    }
}
