//! The hook thread: event taps in a run loop of their own, and what becomes of a key press.
//!
//! **Listen-only taps in the login session.** The tap gets a copy of each event while the original
//! goes on to the app without waiting for us, so however slow or broken Sauron is, typing isn't.
//! Nothing has to be held back: the character that completes a keyword arrives in the app and is
//! deleted with the rest, as on Windows. Our own events can't overtake it, since they are posted
//! after the copy was made and go through the same queue. The taps sit behind those of other apps
//! (*tail append*), so they see keys the way remapping tools have left them.
//!
//! **Two taps**, for keys and for clicks. In a single one macOS would silently leave out the keys if
//! it didn't like us listening to them; a tap for keys alone fails visibly.
//!
//! **Characters** are part of the event. The window server translates each key press with the user's
//! layout, Shift, Option, Caps Lock and a pending dead key before any tap sees it, and
//! `CGEventKeyboardGetUnicodeString` only reads the result (on any thread). So `⌥e` arrives without
//! text and the `e` after it as `é`, and that is what the matcher gets.
//!
//! **Held keys** repeat as events even where they don't in the app: by default most text fields show the
//! accents for a letter instead (*press and hold*). What such an event did to the text can't be known,
//! so it ends the word. Otherwise a keyword with a double letter could match where the app has the letter
//! once, and a character of the user's would be deleted.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopRunResult, CFRunLoopSource, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventTapCallBack, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
use sauron_mac::{app, keys};

use super::{application, check_permission};
use crate::expander::matcher::Input;
use crate::expander::tracker::Tracker;
use crate::expander::{ExpanderError, Job, Shared};

/// How often the thread looks after its taps.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// A tap that macOS switches off again sooner than this isn't switched on again at once. Otherwise the
/// two could keep each other busy, for example after the permission was taken away.
const RESUME_INTERVAL: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------------------------
// The thread
// ---------------------------------------------------------------------------------------------

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Body of the hook thread: installs the taps, reports readiness, runs the run loop until told to
/// stop, then removes the taps. `ready` receives the thread's handle or the reason why not.
pub(in crate::expander) fn hook_thread_main(
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    ready: Sender<Result<HookHandle, ExpanderError>>,
) {
    let taps = match autoreleasepool(|_| Taps::install()) {
        Ok(taps) => taps,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _awake = Awake::new();
    let Some(handle) = HookHandle::for_this_thread() else {
        // Not reached: every thread has a run loop as soon as it asks for it.
        let _ = ready.send(Err(ExpanderError::EventTap));
        return;
    };
    STATE.with(|s| *s.borrow_mut() = Some(HookState::new(Tracker::new(shared, jobs), Some(taps))));
    let _ = ready.send(Ok(handle.clone()));

    handle.run(CHECK_INTERVAL, || with_state(HookState::look_after_taps));

    // Dropping the state removes the taps and drops the job sender, which ends the worker thread.
    drop(STATE.with(|s| s.borrow_mut().take()));
}

/// Keeps App Nap away as long as it lives. Sauron has no window most of the time, so macOS would slow
/// it down, and expansions with it. The Mac itself may still go to sleep.
struct Awake(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Awake {
    fn new() -> Self {
        autoreleasepool(|_| {
            let reason = NSString::from_str("Expanding snippets as they are typed");
            let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep;
            Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason))
        })
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the activity comes from `beginActivityWithOptions:reason:` and is ended only here.
        autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
    }
}

fn with_state(f: impl FnOnce(&mut HookState)) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(state) = s.as_mut()
        {
            f(state);
        }
    });
}

/// The running hook thread, seen from the outside.
#[derive(Clone)]
pub(in crate::expander) struct HookHandle {
    run_loop: SharedRunLoop,
    stop: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

/// A run loop that other threads may stop.
#[derive(Clone)]
struct SharedRunLoop(CFRetained<CFRunLoop>);

// SAFETY: the crate leaves out these markers because sources and timers bound to one thread can be
// reached through a run loop. The object itself is thread-safe according to Apple's "Threading
// Programming Guide", and other threads only retain, release and stop it here (documented to work
// from any thread). It outlives its thread if somebody still holds it.
unsafe impl Send for SharedRunLoop {}
// SAFETY: as above.
unsafe impl Sync for SharedRunLoop {}

impl fmt::Debug for HookHandle {
    /// Without the run loop, which describes itself on several pages.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookHandle").field("stopped", &self.stopped.load(Ordering::Relaxed)).finish_non_exhaustive()
    }
}

impl HookHandle {
    fn for_this_thread() -> Option<Self> {
        Some(Self { run_loop: SharedRunLoop(CFRunLoop::current()?), stop: Arc::default(), stopped: Arc::default() })
    }

    /// Asks the thread to remove its taps and end, and waits a moment until it gets there.
    pub(in crate::expander) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(1);
        // `CFRunLoopStop` does nothing to a loop that isn't running, and this one is left now and
        // then to look after the taps. So repeat it until the thread has noticed.
        while !self.stopped.load(Ordering::Acquire) && Instant::now() < deadline {
            self.run_loop.0.stop();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Runs this thread's run loop until [`HookHandle::stop`], calling `check` every `interval`.
    fn run(&self, interval: Duration, mut check: impl FnMut()) {
        while !self.stop.load(Ordering::Acquire) {
            // SAFETY: a constant exported by CoreFoundation.
            let mode = unsafe { kCFRunLoopDefaultMode };
            let result = CFRunLoop::run_in_mode(mode, interval.as_secs_f64(), false);
            if result == CFRunLoopRunResult::Finished {
                // There is no tap to wait for, because the permission is gone. Without this pause the
                // thread would spin.
                let until = Instant::now() + interval;
                while !self.stop.load(Ordering::Acquire) && Instant::now() < until {
                    std::thread::sleep(interval.min(Duration::from_millis(100)));
                }
            }
            if result != CFRunLoopRunResult::Stopped {
                autoreleasepool(|_| check());
            }
        }
        self.stopped.store(true, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------------------------
// The taps
// ---------------------------------------------------------------------------------------------

struct Taps {
    keyboard: Tap,
    /// Only resets the word, so the expander can do without.
    mouse: Option<Tap>,
}

impl Taps {
    /// Creates both taps and adds them to this thread's run loop. Checks the permission first,
    /// since macOS would ask the user otherwise.
    fn install() -> Result<Self, ExpanderError> {
        check_permission()?;
        let keyboard = Tap::new(&[CGEventType::KeyDown]).ok_or(ExpanderError::EventTap)?;
        let mouse = Tap::new(&[CGEventType::LeftMouseDown, CGEventType::RightMouseDown, CGEventType::OtherMouseDown]);
        if mouse.is_none() {
            log::warn!("snippets: no event tap for the mouse; clicks will not reset the typed word");
        }
        Ok(Self { keyboard, mouse })
    }

    fn enable(&self) {
        self.keyboard.enable();
        if let Some(mouse) = &self.mouse {
            mouse.enable();
        }
    }

    fn working(&self) -> bool {
        self.keyboard.is_enabled() && self.mouse.as_ref().is_none_or(Tap::is_enabled)
    }
}

/// A listen-only event tap in the run loop of the thread that made it. Removed on drop.
struct Tap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

impl Tap {
    fn new(types: &[CGEventType]) -> Option<Self> {
        let mask = types.iter().fold(0, |mask, kind| mask | event_bit(*kind));
        // SAFETY: `tap_callback` has the required signature and accepts whatever the system may
        // pass; it doesn't use the user info.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                mask,
                tap_callback_pointer(),
                std::ptr::null_mut(),
            )
        }?;
        let source = CFMachPort::new_run_loop_source(None, Some(&port), 0);
        let (Some(source), Some(run_loop)) = (source, CFRunLoop::current()) else {
            port.invalidate();
            return None;
        };
        // SAFETY: a constant exported by CoreFoundation.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        let tap = Self { port, source };
        tap.enable();
        Some(tap)
    }

    fn enable(&self) {
        CGEvent::tap_enable(&self.port, true);
    }

    fn is_enabled(&self) -> bool {
        CGEvent::tap_is_enabled(&self.port)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // The run loop keeps the source, and the source the port, until the source is invalid.
        CGEvent::tap_enable(&self.port, false);
        self.source.invalidate();
        self.port.invalidate();
    }
}

fn event_bit(kind: CGEventType) -> CGEventMask {
    1 << kind.0
}

/// Runs in the run loop of the hook thread for every event.
///
/// # Safety
///
/// Only for `CGEventTapCreate`: `event` must be a valid event or null.
unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: *mut CGEvent,
    _user_info: *mut c_void,
) -> *mut CGEvent {
    // A panic must not unwind through the system's run loop.
    let result = catch_unwind(AssertUnwindSafe(|| {
        autoreleasepool(|_| {
            // SAFETY: the system owns the event and keeps it alive during this call.
            let event = unsafe { event.as_ref() };
            with_state(|state| state.on_event(kind, event));
        });
    }));
    if result.is_err() {
        log::error!("snippets: handling a key press failed");
    }
    // Ignored for a listen-only tap.
    event
}

fn tap_callback_pointer() -> CGEventTapCallBack {
    type Callback =
        unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, *mut CGEvent, *mut c_void) -> *mut CGEvent;
    // The bindings promise a non-null event, but the "tap disabled" notices may come without one.
    // SAFETY: the two types differ only in `*mut` and `NonNull`, which are passed the same way.
    unsafe { std::mem::transmute::<Option<Callback>, CGEventTapCallBack>(Some(tap_callback)) }
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

struct HookState {
    tracker: Tracker,
    keys: KeyReader,
    /// `None` while macOS doesn't let us listen.
    taps: Option<Taps>,
    /// When a tap that macOS had switched off was last switched on again.
    resumed: Option<Instant>,
}

impl HookState {
    fn new(tracker: Tracker, taps: Option<Taps>) -> Self {
        Self { tracker, keys: KeyReader::default(), taps, resumed: None }
    }

    /// Runs inside the tap's callback: must stay fast (no I/O, no blocking).
    fn on_event(&mut self, kind: CGEventType, event: Option<&CGEvent>) {
        match kind {
            CGEventType::KeyDown => {
                if let Some(event) = event {
                    self.on_key(event, keys::secure_input, app::frontmost_pid);
                }
            }
            CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => self.forget(),
            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                // macOS does this when we were too slow, and around secure keyboard entry. Keys have
                // been missed.
                self.forget();
                if self.may_resume(Instant::now())
                    && let Some(taps) = &self.taps
                {
                    taps.enable();
                }
            }
            _ => {}
        }
    }

    /// `secure_input` and `front` are the questions about the system, answered by tests themselves.
    fn on_key(&mut self, event: &CGEvent, secure_input: fn() -> bool, front: impl FnOnce() -> Option<i32>) {
        if CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData) == keys::EVENT_MARK {
            return;
        }
        if !self.tracker.begin() {
            return;
        }
        // Keys typed into password fields don't get here. But if one does, it isn't looked at.
        if secure_input() {
            self.forget();
            return;
        }
        let Some(pid) = front() else {
            self.forget();
            return;
        };
        if !self.tracker.enter(-(pid as isize), || application(pid)) {
            return;
        }
        for input in self.keys.read(event) {
            self.tracker.feed(input);
        }
    }

    /// Whether to switch a tap on again now, or leave it to [`HookState::look_after_taps`].
    fn may_resume(&mut self, now: Instant) -> bool {
        let due = self.resumed.is_none_or(|last| now.saturating_duration_since(last) >= RESUME_INTERVAL);
        if due {
            self.resumed = Some(now);
        }
        due
    }

    fn forget(&mut self) {
        self.keys.dead_key = false;
        self.tracker.reset();
    }

    /// Makes sure that we are still listening. The taps go when the permission is taken away, and
    /// new ones are made when it returns.
    fn look_after_taps(&mut self) {
        if keys::secure_input() {
            // Keys are being typed that we don't see, so the word is no longer what it was.
            self.forget();
        }
        if let Some(taps) = self.taps.take() {
            if check_permission().is_ok() {
                if !taps.working() {
                    self.forget();
                    taps.enable();
                }
                if taps.working() {
                    self.taps = Some(taps);
                    return;
                }
            }
            self.forget();
            log::warn!("snippets: macOS no longer lets us listen; expansion pauses");
        }
        match Taps::install() {
            Ok(taps) => {
                log::info!("snippets: listening again");
                self.taps = Some(taps);
            }
            Err(e) => log::debug!("snippets: still not listening: {e}"),
        }
    }
}

/// Insert on PC keyboards, Help on old Apple ones.
const HELP: u16 = 114;
/// 英数 and かな on Japanese keyboards: they switch the input method and type nothing.
const JIS_EISU: u16 = 102;
const JIS_KANA: u16 = 104;

/// Turns key presses into matcher input.
#[derive(Default)]
struct KeyReader {
    /// The last key was a dead key, so an accent is waiting for its letter.
    dead_key: bool,
}

impl KeyReader {
    fn read(&mut self, event: &CGEvent) -> Vec<Input> {
        let flags = CGEvent::flags(Some(event));
        let code = CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode);
        let code = u16::try_from(code).unwrap_or(u16::MAX);
        let held = CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventAutorepeat) != 0;
        self.inputs(code, flags, held, || text_of(event))
    }

    /// `held` says that the key was pressed before and repeats now. `text` is only called for keys that
    /// type something.
    fn inputs(&mut self, code: u16, flags: CGEventFlags, held: bool, text: impl FnOnce() -> String) -> Vec<Input> {
        let accent_waits = std::mem::take(&mut self.dead_key);
        if flags.intersects(CGEventFlags::MaskCommand | CGEventFlags::MaskControl) {
            return vec![Input::Reset];
        }
        let option = flags.contains(CGEventFlags::MaskAlternate);
        match code {
            // With ⌥ these delete a word or do something of the app's own. With a waiting accent they
            // type it or take it back, and how many characters that makes is the app's secret.
            keys::DELETE | keys::RETURN | keys::KEYPAD_ENTER | keys::TAB if option || accent_waits => {
                vec![Input::Reset]
            }
            keys::DELETE => vec![Input::Backspace],
            keys::RETURN | keys::KEYPAD_ENTER => vec![Input::Enter],
            keys::TAB => vec![Input::Tab],
            keys::ESCAPE
            | keys::LEFT
            | keys::RIGHT
            | keys::UP
            | keys::DOWN
            | keys::HOME
            | keys::END
            | keys::PAGE_UP
            | keys::PAGE_DOWN
            | keys::FORWARD_DELETE
            | HELP => vec![Input::Reset],
            JIS_EISU | JIS_KANA => Vec::new(),
            // Function keys, and shortcuts of the fn (Globe) key such as fn-E for emoji.
            _ if flags.contains(CGEventFlags::MaskSecondaryFn) => vec![Input::Reset],
            _ => {
                let text = text();
                // Nothing yet: a dead key. The letter that follows arrives with its accent.
                self.dead_key = text.is_empty();
                if held {
                    // One more character, or the menu with the accents.
                    return vec![Input::Reset];
                }
                text.chars().map(input_for).collect()
            }
        }
    }
}

fn input_for(c: char) -> Input {
    match c {
        // `NSUpArrowFunctionKey` and so on: AppKit's stand-ins for keys without a character. The end of
        // that range is left out, for there are real characters (U+F8FF, the Apple logo).
        '\u{F700}'..='\u{F7FF}' => Input::Reset,
        c => Input::Char(c),
    }
}

/// The characters a key press types; empty for dead keys.
fn text_of(event: &CGEvent) -> String {
    // Keys type a few units at most; events made by programs carry up to 20 as a rule.
    let mut units = [0u16; 64];
    let mut length = 0;
    // SAFETY: both pointers are valid for the call, the second for as many units as stated.
    unsafe {
        CGEvent::keyboard_get_unicode_string(Some(event), units.len() as _, &raw mut length, units.as_mut_ptr());
    }
    let length = usize::try_from(length).unwrap_or(units.len()).min(units.len());
    String::from_utf16_lossy(&units[..length])
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::expander::matcher::Delimiter;
    use crate::expander::{ExpanderConfig, ExpansionMode};
    use crate::store::{SnippetDraft, SnippetStore};

    // Events are made here but never posted, and no tap is created.

    const PLAIN: CGEventFlags = CGEventFlags::empty();
    const SHIFT: CGEventFlags = CGEventFlags::MaskShift;
    const OPTION: CGEventFlags = CGEventFlags::MaskAlternate;
    /// A key that types whatever the test says.
    const LETTER: u16 = 0;

    fn event(code: u16, flags: CGEventFlags, text: &str) -> CFRetained<CGEvent> {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("event");
        CGEvent::set_flags(Some(&event), flags);
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: pointer and length describe the vector, which is only read.
        unsafe { CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr()) };
        event
    }

    /// The same key press, repeated because the key is still down.
    fn repeated(code: u16, flags: CGEventFlags, text: &str) -> CFRetained<CGEvent> {
        let event = event(code, flags, text);
        CGEvent::set_integer_value_field(Some(&event), CGEventField::KeyboardEventAutorepeat, 1);
        event
    }

    fn read(code: u16, flags: CGEventFlags, text: &str) -> Vec<Input> {
        KeyReader::default().read(&event(code, flags, text))
    }

    // ------------------------------------------------------------------------------ reading keys

    #[test]
    fn text_is_taken_from_the_event() {
        for text in ["a", "Ä", "日", "😀", "´x", "", "a whole snippet of 30 letters!"] {
            assert_eq!(text_of(&event(LETTER, PLAIN, text)), text);
        }
    }

    #[test]
    fn typing_keys() {
        assert_eq!(read(LETTER, PLAIN, "a"), [Input::Char('a')]);
        assert_eq!(read(LETTER, SHIFT, "A"), [Input::Char('A')]);
        assert_eq!(read(LETTER, CGEventFlags::MaskAlphaShift, "A"), [Input::Char('A')], "Caps Lock");
        assert_eq!(read(keys::SPACE, PLAIN, " "), [Input::Char(' ')]);
        // ⌥ is typing: @ on a German keyboard, the Apple logo on many.
        assert_eq!(read(37, OPTION, "@"), [Input::Char('@')]);
        assert_eq!(read(40, OPTION | SHIFT, "\u{F8FF}"), [Input::Char('\u{F8FF}')]);
        assert_eq!(read(87, CGEventFlags::MaskNumericPad, "5"), [Input::Char('5')]);
        assert_eq!(read(LETTER, PLAIN, "´x"), [Input::Char('´'), Input::Char('x')]);
    }

    #[test]
    fn editing_keys() {
        assert_eq!(read(keys::DELETE, PLAIN, "\u{8}"), [Input::Backspace]);
        assert_eq!(read(keys::DELETE, SHIFT, "\u{8}"), [Input::Backspace]);
        assert_eq!(read(keys::RETURN, PLAIN, "\r"), [Input::Enter]);
        assert_eq!(read(keys::RETURN, SHIFT, "\r"), [Input::Enter]);
        assert_eq!(read(keys::KEYPAD_ENTER, CGEventFlags::MaskNumericPad, "\u{3}"), [Input::Enter]);
        assert_eq!(read(keys::TAB, PLAIN, "\t"), [Input::Tab]);
        for code in [keys::DELETE, keys::RETURN, keys::TAB] {
            assert_eq!(read(code, OPTION, "\u{8}"), [Input::Reset], "{code} with Option");
        }
        let arrow = CGEventFlags::MaskSecondaryFn | CGEventFlags::MaskNumericPad;
        for code in [keys::LEFT, keys::RIGHT, keys::UP, keys::DOWN] {
            assert_eq!(read(code, arrow, "\u{1c}"), [Input::Reset], "{code}");
        }
        for code in [keys::ESCAPE, keys::HOME, keys::END, keys::PAGE_UP, keys::PAGE_DOWN, keys::FORWARD_DELETE, HELP] {
            assert_eq!(read(code, PLAIN, "x"), [Input::Reset], "{code}");
        }
        assert_eq!(read(122, CGEventFlags::MaskSecondaryFn, "\u{10}"), [Input::Reset], "F1");
        assert_eq!(read(122, PLAIN, "\u{F704}"), [Input::Reset], "F1 as AppKit writes it");
        assert_eq!(read(JIS_KANA, PLAIN, ""), []);
    }

    #[test]
    fn shortcuts_end_the_word() {
        for flags in [
            CGEventFlags::MaskCommand,
            CGEventFlags::MaskControl,
            CGEventFlags::MaskCommand | SHIFT,
            CGEventFlags::MaskControl | OPTION,
            CGEventFlags::MaskSecondaryFn,
        ] {
            assert_eq!(read(LETTER, flags, "a"), [Input::Reset], "{flags:?}");
        }
        assert_eq!(read(keys::DELETE, CGEventFlags::MaskCommand, "\u{8}"), [Input::Reset]);
    }

    #[test]
    fn held_keys() {
        let read = |code, flags, text: &str| KeyReader::default().read(&repeated(code, flags, text));
        for (code, flags, text) in [(14, PLAIN, "e"), (14, SHIFT, "E"), (keys::SPACE, PLAIN, " "), (14, OPTION, "")] {
            assert_eq!(read(code, flags, text), [Input::Reset], "{text:?}");
        }
        // These do repeat everywhere.
        assert_eq!(read(keys::DELETE, PLAIN, "\u{8}"), [Input::Backspace]);
        assert_eq!(read(keys::RETURN, PLAIN, "\r"), [Input::Enter]);
        assert_eq!(read(keys::TAB, PLAIN, "\t"), [Input::Tab]);
    }

    #[test]
    fn dead_keys() {
        let mut keys = KeyReader::default();
        let mut press = |code, flags, text: &str| keys.read(&event(code, flags, text));
        // ⌥e, e
        assert_eq!(press(14, OPTION, ""), []);
        assert_eq!(press(14, PLAIN, "é"), [Input::Char('é')]);
        // ⌥e, Delete: only the accent goes, but who knows.
        assert_eq!(press(14, OPTION, ""), []);
        assert_eq!(press(keys::DELETE, PLAIN, "\u{8}"), [Input::Reset]);
        assert_eq!(press(keys::DELETE, PLAIN, "\u{8}"), [Input::Backspace], "the accent is settled");
        // ⌥e, Return: the accent is typed after all.
        assert_eq!(press(14, OPTION, ""), []);
        assert_eq!(press(keys::RETURN, PLAIN, "´\r"), [Input::Reset]);
        // ⌥e, ⌘S, Delete
        assert_eq!(press(14, OPTION, ""), []);
        assert_eq!(press(1, CGEventFlags::MaskCommand, "s"), [Input::Reset]);
        assert_eq!(press(keys::DELETE, PLAIN, "\u{8}"), [Input::Backspace]);
    }

    // ------------------------------------------------------------------- from events to expansions

    struct Desk {
        hook: HookState,
        jobs: Receiver<Job>,
        shared: Arc<Shared>,
        front: Option<i32>,
        secure: bool,
    }

    /// No process has this id, so nothing is known about the "application".
    const EDITOR: i32 = i32::MAX - 1;

    impl Desk {
        fn new(mode: ExpansionMode) -> Self {
            let store = SnippetStore::in_memory();
            store.create(SnippetDraft::new("Signature", "Best").keyword(";sig")).unwrap();
            store.create(SnippetDraft::new("Coffee", "Kaffee").keyword(";café")).unwrap();
            let shared = Arc::new(Shared::new(ExpanderConfig { mode, ..ExpanderConfig::default() }, store));
            let (tx, jobs) = channel();
            let tracker = Tracker::new(Arc::clone(&shared), tx);
            let hook = HookState::new(tracker, None);
            Self { hook, jobs, shared, front: Some(EDITOR), secure: false }
        }

        fn press_event(&mut self, event: &CGEvent) {
            let secure = if self.secure { || true } else { || false };
            let front = self.front;
            self.hook.on_key(event, secure, || front);
        }

        fn press(&mut self, code: u16, flags: CGEventFlags, text: &str) {
            self.press_event(&event(code, flags, text));
        }

        fn type_text(&mut self, text: &str) {
            for c in text.chars() {
                self.press(LETTER, PLAIN, c.encode_utf8(&mut [0; 4]));
            }
        }

        /// Keywords matched since the last call.
        fn matched(&self) -> Vec<String> {
            self.jobs.try_iter().map(|job| job.keyword).collect()
        }
    }

    #[test]
    fn typed_keywords_become_jobs() {
        let mut desk = Desk::new(ExpansionMode::Immediately);
        desk.type_text("Hello ;sig");
        let job = desk.jobs.try_recv().unwrap();
        assert_eq!((job.keyword.as_str(), job.delete_chars), (";sig", 4));
        assert_eq!(job.hwnd, -(EDITOR as isize), "the application, as a handle");
        desk.type_text(";caf");
        desk.press(14, OPTION, "");
        desk.press(14, PLAIN, "é");
        let job = desk.jobs.try_recv().unwrap();
        assert_eq!((job.keyword.as_str(), job.delete_chars), (";café", 5), "accents count as typed");
    }

    #[test]
    fn holding_a_letter_types_it_once() {
        // With press and hold the app has ";e" and shows the accents. ";ee" would match with the repeated
        // press, and three characters would be deleted.
        let mut desk = Desk::new(ExpansionMode::Immediately);
        desk.shared.store.create(SnippetDraft::new("Double", "text").keyword(";ee")).unwrap();
        desk.type_text(";e");
        for _ in 0..3 {
            desk.press_event(&repeated(14, PLAIN, "e"));
        }
        assert_eq!(desk.matched(), Vec::<String>::new());
        desk.type_text("e");
        assert_eq!(desk.matched(), Vec::<String>::new(), "nor afterwards");
        desk.type_text(" ;ee");
        assert_eq!(desk.matched(), [";ee"], "pressed twice it counts");
        // Holding Delete takes back one character each time.
        desk.type_text(";sixx");
        desk.press(keys::DELETE, PLAIN, "\u{8}");
        desk.press_event(&repeated(keys::DELETE, PLAIN, "\u{8}"));
        desk.type_text("g");
        assert_eq!(desk.matched(), [";sig"]);
    }

    #[test]
    fn delimiters_are_reported_not_swallowed() {
        let mut desk = Desk::new(ExpansionMode::AfterDelimiterKeep);
        desk.type_text(";sig ");
        let job = desk.jobs.try_recv().unwrap();
        assert_eq!((job.delete_chars, job.restore_delimiter), (5, Some(Delimiter::Char(' '))));
        desk.type_text(";sig");
        desk.press(keys::RETURN, PLAIN, "\r");
        assert_eq!(desk.jobs.try_recv().unwrap().restore_delimiter, Some(Delimiter::Enter));
        let mut desk = Desk::new(ExpansionMode::AfterDelimiterDiscard);
        desk.type_text(";sig");
        desk.press(keys::TAB, PLAIN, "\t");
        let job = desk.jobs.try_recv().unwrap();
        assert_eq!((job.delete_chars, job.restore_delimiter), (5, None));
    }

    #[test]
    fn whatever_moves_the_caret_ends_the_word() {
        let mut desk = Desk::new(ExpansionMode::Immediately);
        let mut interrupted_by = |what: &str, interrupt: &dyn Fn(&mut Desk)| {
            desk.type_text(";si");
            interrupt(&mut desk);
            desk.type_text("g");
            assert_eq!(desk.matched(), Vec::<String>::new(), "{what}");
            desk.type_text(" ;sig");
            assert_eq!(desk.matched(), [";sig"], "typing goes on after {what}");
        };
        interrupted_by("an arrow", &|d| d.press(keys::LEFT, CGEventFlags::MaskSecondaryFn, ""));
        interrupted_by("Command-A", &|d| d.press(LETTER, CGEventFlags::MaskCommand, "a"));
        interrupted_by("Control-E", &|d| d.press(14, CGEventFlags::MaskControl, "\u{5}"));
        interrupted_by("another app", &|d| d.front = Some(d.front.unwrap() - 1));
        interrupted_by("no app", &|d| {
            let front = d.front.take();
            d.type_text("x");
            d.front = front;
        });
        for click in [CGEventType::LeftMouseDown, CGEventType::RightMouseDown, CGEventType::OtherMouseDown] {
            interrupted_by("a click", &|d| d.hook.on_event(click, None));
        }
        for notice in [CGEventType::TapDisabledByTimeout, CGEventType::TapDisabledByUserInput] {
            interrupted_by("a pause of the tap", &|d| d.hook.on_event(notice, None));
        }
    }

    #[test]
    fn password_fields_are_not_recorded() {
        let mut desk = Desk::new(ExpansionMode::Immediately);
        desk.type_text(";si");
        desk.secure = true;
        desk.type_text("g;sig");
        desk.secure = false;
        desk.type_text("g");
        assert_eq!(desk.matched(), Vec::<String>::new());
        desk.type_text(";sig");
        assert_eq!(desk.matched(), [";sig"]);
    }

    #[test]
    fn our_own_typing_is_ignored() {
        let mut desk = Desk::new(ExpansionMode::Immediately);
        desk.type_text(";si");
        for text in ["x", ";sig", "g"] {
            let event = event(LETTER, PLAIN, text);
            CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, keys::EVENT_MARK);
            desk.press_event(&event);
        }
        assert_eq!(desk.matched(), Vec::<String>::new());
        desk.type_text("g");
        assert_eq!(desk.matched(), [";sig"], "as if it had never been there");
    }

    #[test]
    fn disabled_apps_and_switching_off() {
        let mut desk = Desk::new(ExpansionMode::Immediately);
        // This test itself is the only application we know something about.
        let own = i32::try_from(std::process::id()).unwrap();
        desk.front = Some(own);
        let config = ExpanderConfig { disabled_apps: vec![application(own).exe], ..ExpanderConfig::default() };
        *desk.shared.config.lock().unwrap() = config;
        desk.type_text(";sig");
        assert_eq!(desk.matched(), Vec::<String>::new());
        desk.front = Some(EDITOR);
        desk.type_text(";sig");
        assert_eq!(desk.matched(), [";sig"]);
        desk.shared.enabled.store(false, Ordering::Relaxed);
        desk.type_text(";sig");
        assert_eq!(desk.matched(), Vec::<String>::new());
    }

    // --------------------------------------------------------------------------------- the thread

    #[test]
    fn app_nap_can_be_kept_away_from_any_thread() {
        std::thread::spawn(|| drop(Awake::new())).join().unwrap();
        // Two at a time, as when the expander is stopped and started again.
        let (first, second) = (Awake::new(), Awake::new());
        drop(first);
        drop(second);
    }

    #[test]
    fn taps_are_not_resumed_in_a_frenzy() {
        let hook = &mut Desk::new(ExpansionMode::Immediately).hook;
        let start = Instant::now();
        assert!(hook.may_resume(start), "at once the first time");
        assert!(!hook.may_resume(start) && !hook.may_resume(start + RESUME_INTERVAL / 2));
        assert!(hook.may_resume(start + RESUME_INTERVAL), "waiting doesn't start over with every attempt");
    }

    #[test]
    fn the_masks_name_the_events() {
        assert_eq!(event_bit(CGEventType::KeyDown), 1 << 10);
        assert_eq!(event_bit(CGEventType::LeftMouseDown) | event_bit(CGEventType::RightMouseDown), 0b1010);
        assert!(tap_callback_pointer().is_some());
    }

    #[test]
    fn the_callback_takes_whatever_comes() {
        let nothing = std::ptr::null_mut();
        for kind in [CGEventType::TapDisabledByTimeout, CGEventType::KeyDown, CGEventType::Null] {
            // SAFETY: null is allowed for the event. This thread has no state, so nothing happens.
            assert!(unsafe { tap_callback(std::ptr::null_mut(), kind, nothing, std::ptr::null_mut()) }.is_null());
        }
        let event = event(LETTER, PLAIN, "a");
        let pointer: *mut CGEvent = CFRetained::as_ptr(&event).as_ptr();
        // SAFETY: a valid event, alive until the end of this function.
        let passed_on =
            unsafe { tap_callback(std::ptr::null_mut(), CGEventType::KeyDown, pointer, std::ptr::null_mut()) };
        assert_eq!(passed_on, pointer);
    }

    /// Runs a hook thread's loop, with a port that never receives anything in place of the taps.
    fn run_loop_thread(with_source: bool) -> (HookHandle, std::thread::JoinHandle<u32>) {
        let (tx, rx) = channel();
        let thread = std::thread::spawn(move || {
            let port = with_source.then(|| {
                // SAFETY: no callback and no context, which the function allows.
                unsafe { CFMachPort::new(None, None, std::ptr::null_mut(), std::ptr::null_mut()) }.expect("port")
            });
            if let Some(port) = &port {
                let source = CFMachPort::new_run_loop_source(None, Some(port), 0).expect("source");
                // SAFETY: a constant exported by CoreFoundation.
                CFRunLoop::current().unwrap().add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            }
            let handle = HookHandle::for_this_thread().unwrap();
            tx.send(handle.clone()).unwrap();
            let mut checks = 0;
            handle.run(Duration::from_millis(20), || checks += 1);
            if let Some(port) = port {
                port.invalidate();
            }
            checks
        });
        (rx.recv().unwrap(), thread)
    }

    #[test]
    fn the_loop_checks_regularly_and_stops_at_once() {
        for with_source in [true, false] {
            let (handle, thread) = run_loop_thread(with_source);
            std::thread::sleep(Duration::from_millis(300));
            let t = Instant::now();
            handle.stop();
            let checks = thread.join().unwrap();
            assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
            assert!((2..=16).contains(&checks), "neither asleep nor spinning: {checks} (source: {with_source})");
        }
    }

    #[test]
    fn stopping_wins_the_race_against_starting() {
        for _ in 0..50 {
            let (handle, thread) = run_loop_thread(true);
            handle.stop();
            assert!(handle.stopped.load(Ordering::Acquire));
            assert_eq!(format!("{handle:?}"), "HookHandle { stopped: true, .. }");
            thread.join().unwrap();
            handle.stop();
        }
    }
}
