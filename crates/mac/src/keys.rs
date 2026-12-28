//! Synthetic keystrokes, typing, media keys, and what the keyboard is doing.
//!
//! Everything that posts events needs the Accessibility permission ([`Error::NotTrusted`]
//! otherwise) and goes to whichever app is in front, so activate the target first
//! ([`crate::window::activate`]) and let the user's own modifier keys come up
//! ([`wait_for_modifiers_up`]). All events carry [`EVENT_MARK`].
//!
//! Building the events and posting them are separate steps; tests only do the first.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bitflags::bitflags;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
};

use crate::{Error, Result, main_thread, permissions};

/// Found in `kCGEventSourceUserData` of every event this crate posts (it spells `SAURON`). Event
/// taps check for it, so that the snippet expander never reacts to Sauron's own typing.
pub const EVENT_MARK: i64 = 0x5341_5552_4F4E;

/// ANSI `A`. The letter constants name positions on a US keyboard; for shortcuts use
/// [`keycode_for_char`], which knows the user's layout.
pub const A: u16 = 0;
/// ANSI `X`.
pub const X: u16 = 7;
/// ANSI `C`.
pub const C: u16 = 8;
/// ANSI `V`.
pub const V: u16 = 9;
/// Return.
pub const RETURN: u16 = 36;
/// Tab.
pub const TAB: u16 = 48;
/// Space bar.
pub const SPACE: u16 = 49;
/// Delete to the left (Backspace).
pub const DELETE: u16 = 51;
/// Escape.
pub const ESCAPE: u16 = 53;
/// Enter on the numeric keypad.
pub const KEYPAD_ENTER: u16 = 76;
/// Home.
pub const HOME: u16 = 115;
/// Page up.
pub const PAGE_UP: u16 = 116;
/// Delete to the right.
pub const FORWARD_DELETE: u16 = 117;
/// End.
pub const END: u16 = 119;
/// Page down.
pub const PAGE_DOWN: u16 = 121;
/// Left arrow.
pub const LEFT: u16 = 123;
/// Right arrow.
pub const RIGHT: u16 = 124;
/// Down arrow.
pub const DOWN: u16 = 125;
/// Up arrow.
pub const UP: u16 = 126;

bitflags! {
    /// Modifier keys.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct Mods: u8 {
        /// ⌘ Command.
        const CMD = 1;
        /// ⇧ Shift.
        const SHIFT = 2;
        /// ⌥ Option.
        const OPTION = 4;
        /// ⌃ Control.
        const CONTROL = 8;
    }
}

/// Each modifier with its event flag and the device-dependent bit of its left key, which some
/// apps (virtual machines, remote desktops) look at instead.
const MODIFIERS: [(Mods, CGEventFlags, u64); 4] = [
    (Mods::CMD, CGEventFlags::MaskCommand, 0x08),
    (Mods::SHIFT, CGEventFlags::MaskShift, 0x02),
    (Mods::OPTION, CGEventFlags::MaskAlternate, 0x20),
    (Mods::CONTROL, CGEventFlags::MaskControl, 0x01),
];

fn flags_from_mods(mods: Mods) -> CGEventFlags {
    MODIFIERS
        .iter()
        .filter(|(m, ..)| mods.contains(*m))
        .fold(CGEventFlags::empty(), |all, (_, flag, device)| all | *flag | CGEventFlags::from_bits_retain(*device))
}

fn mods_from_flags(flags: CGEventFlags) -> Mods {
    MODIFIERS.iter().filter(|(_, flag, _)| flags.contains(*flag)).fold(Mods::empty(), |all, (m, ..)| all | *m)
}

/// The modifier keys physically held down right now. Needs no permission.
pub fn modifiers_down() -> Mods {
    mods_from_flags(CGEventSource::flags_state(CGEventSourceStateID::HIDSystemState))
}

/// Waits until the user has let go of all modifier keys (those of the shortcut that opened Sauron,
/// say), so that they don't mix with synthetic keystrokes. `false` when `timeout` passes first.
pub fn wait_for_modifiers_up(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if modifiers_down().is_empty() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether some app has turned on secure keyboard entry, as password fields do. Event taps then
/// receive no keystrokes. Needs no permission.
pub fn secure_input() -> bool {
    layout::secure_input()
}

// ---------------------------------------------------------------------------------------------
// Keystrokes
// ---------------------------------------------------------------------------------------------

/// Presses and releases a key together with modifiers. The user's own modifier keys don't count:
/// the app sees exactly `mods`.
pub fn tap(keycode: u16, mods: Mods) -> Result<()> {
    require_access()?;
    let source = event_source();
    post_all(&key_press(source.as_deref(), keycode, mods)?);
    Ok(())
}

/// Presses the shortcut for a character on the user's keyboard layout: `tap_char('v', Mods::CMD)`
/// pastes on every layout. Fails with [`Error::NotSupported`] for characters that aren't on a key.
pub fn tap_char(c: char, mods: Mods) -> Result<()> {
    require_access()?;
    tap(keycode_for_char(c).ok_or(Error::NotSupported("there is no key for this character"))?, mods)
}

/// Types text into the app in front, whatever the keyboard layout. Line breaks and tabs become
/// presses of Return and Tab, so in a chat window a line break may send the message; paste longer
/// or multi-line text instead.
///
/// Blocks while typing, for about 2 ms per 20 characters. For slow apps use [`type_text_paced`].
pub fn type_text(text: &str) -> Result<()> {
    type_text_paced(text, Duration::from_millis(2))
}

/// [`type_text`] with a chosen pause after every piece of at most 20 characters.
pub fn type_text_paced(text: &str, delay: Duration) -> Result<()> {
    require_access()?;
    let source = event_source();
    for stroke in strokes(text) {
        match stroke {
            Stroke::Key(code) => post_all(&key_press(source.as_deref(), code, Mods::empty())?),
            Stroke::Text(units) => post_all(&text_press(source.as_deref(), &units)?),
        }
        pause(delay);
    }
    Ok(())
}

/// Presses Delete `n` times to remove what was typed, pausing for `delay` after each.
pub fn backspaces(n: usize, delay: Duration) -> Result<()> {
    presses(DELETE, n, delay)
}

/// Presses a key `n` times without modifiers (arrows, say), pausing for `delay` after each.
pub fn presses(keycode: u16, n: usize, delay: Duration) -> Result<()> {
    require_access()?;
    let source = event_source();
    for _ in 0..n {
        post_all(&key_press(source.as_deref(), keycode, Mods::empty())?);
        pause(delay);
    }
    Ok(())
}

fn pause(delay: Duration) {
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }
}

fn require_access() -> Result<()> {
    if permissions::accessibility() { Ok(()) } else { Err(Error::NotTrusted) }
}

/// Where events claim to come from. All events made from this source are marked.
fn event_source() -> Option<CFRetained<CGEventSource>> {
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)?;
    CGEventSource::set_user_data(Some(&source), EVENT_MARK);
    // By default macOS drops what the user types for a quarter of a second after a synthetic
    // event. Losing the user's keystrokes is worse than mixing them.
    CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
    Some(source)
}

/// Key down and key up.
type Press = [CFRetained<CGEvent>; 2];

const NO_EVENT: Error = Error::NotSupported("macOS couldn't create a keyboard event");

fn key_press(source: Option<&CGEventSource>, keycode: u16, mods: Mods) -> Result<Press> {
    let event = |down| -> Result<CFRetained<CGEvent>> {
        let event = CGEvent::new_keyboard_event(source, keycode, down).ok_or(NO_EVENT)?;
        // A new event carries the modifiers held right now. Keep only what belongs to the key
        // itself (arrows and the like count as "function" keys) and add ours.
        let kept = CGEvent::flags(Some(&event))
            & (CGEventFlags::MaskSecondaryFn | CGEventFlags::MaskNumericPad | CGEventFlags::MaskNonCoalesced);
        CGEvent::set_flags(Some(&event), kept | flags_from_mods(mods));
        mark(&event);
        Ok(event)
    };
    Ok([event(true)?, event(false)?])
}

/// A press that types `units` (at most [`MAX_UNITS`]) instead of what the key says.
fn text_press(source: Option<&CGEventSource>, units: &[u16]) -> Result<Press> {
    let press = key_press(source, 0, Mods::empty())?;
    for event in &press {
        // SAFETY: pointer and length describe the slice, which is only read.
        unsafe { CGEvent::keyboard_set_unicode_string(Some(event), units.len() as _, units.as_ptr()) };
    }
    Ok(press)
}

fn mark(event: &CGEvent) {
    CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, EVENT_MARK);
}

fn post_all(events: &[CFRetained<CGEvent>]) {
    for event in events {
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
    }
}

/// `CGEventKeyboardSetUnicodeString` silently ignores what goes beyond this many UTF-16 units.
const MAX_UNITS: usize = 20;

/// One thing to do while typing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stroke {
    /// Up to [`MAX_UNITS`] UTF-16 units in one event.
    Text(Vec<u16>),
    /// A real key.
    Key(u16),
}

/// Splits text into strokes. Characters outside the basic plane are never cut in half, and what
/// belongs to one visible character (accents, emoji joined from several) stays together as long as
/// it fits into one event.
fn strokes(text: &str) -> Vec<Stroke> {
    fn flush(units: &mut Vec<u16>, out: &mut Vec<Stroke>) {
        if !units.is_empty() {
            out.push(Stroke::Text(std::mem::take(units)));
        }
    }

    let mut out = Vec::new();
    let mut piece: Vec<u16> = Vec::with_capacity(MAX_UNITS);
    // Where the last visible character begins in `piece`.
    let mut cluster = 0;
    let mut previous = '\0';
    for c in text.chars() {
        let key = match c {
            '\n' if previous == '\r' => None,
            '\n' | '\r' => Some(RETURN),
            '\t' => Some(TAB),
            _ => {
                if !joins(previous, c) {
                    cluster = piece.len();
                }
                if piece.len() + c.len_utf16() > MAX_UNITS {
                    if cluster == 0 {
                        // One character longer than an event: it has to be cut somewhere.
                        cluster = piece.len();
                    }
                    let rest = piece.split_off(cluster);
                    flush(&mut piece, &mut out);
                    piece = rest;
                    cluster = 0;
                }
                piece.extend_from_slice(c.encode_utf16(&mut [0; 2]));
                previous = c;
                continue;
            }
        };
        previous = c;
        flush(&mut piece, &mut out);
        cluster = 0;
        out.extend(key.map(Stroke::Key));
    }
    flush(&mut piece, &mut out);
    out
}

/// Whether `c` continues the visible character that `previous` is part of. Covers what people
/// type: accents, variation selectors, skin tones, joined emoji and flags (which may be kept
/// together in longer runs than necessary; that does no harm).
fn joins(previous: char, c: char) -> bool {
    const JOINER: char = '\u{200D}';
    let regional = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    c == JOINER
        || previous == JOINER
        || matches!(c,
            '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{E0020}'..='\u{E007F}')
        || (regional(previous) && regional(c))
}

// ---------------------------------------------------------------------------------------------
// Media keys
// ---------------------------------------------------------------------------------------------

/// The media keys in the top row of Apple's keyboards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKey {
    /// Play or pause.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
    /// Louder, by one step.
    VolumeUp,
    /// Quieter, by one step.
    VolumeDown,
    /// Sound on or off.
    Mute,
}

impl MediaKey {
    /// `NX_KEYTYPE_…` from <IOKit/hidsystem/ev_keymap.h>.
    fn code(self) -> isize {
        match self {
            MediaKey::VolumeUp => 0,
            MediaKey::VolumeDown => 1,
            MediaKey::Mute => 7,
            MediaKey::PlayPause => 16,
            MediaKey::Next => 17,
            MediaKey::Previous => 18,
        }
    }
}

/// Presses and releases a media key. macOS then does what it does for the real key: the volume
/// shows on screen, and play controls whichever app played last (Music opens if none did).
pub fn tap_media_key(key: MediaKey) -> Result<()> {
    require_access()?;
    for event in media_press(key)? {
        // These belong to the lowest level, where the keyboard driver puts the real ones.
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }
    Ok(())
}

/// `NX_KEYDOWN` and `NX_KEYUP`, as they appear in the events.
const MEDIA_DOWN: isize = 0xA;
const MEDIA_UP: isize = 0xB;

/// Key code, state and (zero) repeat flag, packed the way `IOKit` does.
fn media_data(key: MediaKey, state: isize) -> isize {
    (key.code() << 16) | (state << 8)
}

fn media_press(key: MediaKey) -> Result<Press> {
    /// `NX_SUBTYPE_AUX_CONTROL_BUTTONS`
    const AUX_CONTROL_BUTTONS: i16 = 8;

    let event = |state: isize| {
        autoreleasepool(|_| {
            let event =
                NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                    NSEventType::SystemDefined,
                    CGPoint { x: 0.0, y: 0.0 },
                    NSEventModifierFlags::from_bits_retain((state as usize) << 8),
                    0.0,
                    0,
                    None,
                    AUX_CONTROL_BUTTONS,
                    media_data(key, state),
                    -1,
                );
            let event: CFRetained<CGEvent> = event.and_then(|e| e.CGEvent()).ok_or(NO_EVENT)?.into();
            mark(&event);
            Ok(event)
        })
    };
    Ok([event(MEDIA_DOWN)?, event(MEDIA_UP)?])
}

// ---------------------------------------------------------------------------------------------
// Keyboard layout
// ---------------------------------------------------------------------------------------------

/// How long to wait for the main thread to say which layout is in use.
const LAYOUT_TIMEOUT: Duration = Duration::from_millis(150);

/// The last layout seen.
static LAYOUT: Mutex<Option<Arc<KeyTable>>> = Mutex::new(None);

/// The key that produces `c` in shortcuts on the user's current keyboard layout, so that ⌘V is
/// where the user's V is on AZERTY or Dvorak. Upper and lower case are the same key.
///
/// "In shortcuts" means while ⌘ is held: layouts for other scripts then give Latin letters, and
/// some (Dvorak – QWERTY ⌘) move the keys. Characters missing there are looked up without ⌘, and
/// finally in the US layout. `None` for characters that aren't on any key.
///
/// macOS only tells the layout on the main thread. Elsewhere, the main thread is asked and given
/// 150 ms; if it is too busy, or its run loop isn't running, the last known layout is used, and if
/// there is none, the US layout.
pub fn keycode_for_char(c: char) -> Option<u16> {
    let c = c.to_lowercase().next().unwrap_or(c);
    current_table().and_then(|table| table.key_for(c)).or_else(|| ansi_keycode(c))
}

/// What the user's keyboard layout has on the key where a US keyboard has `c`: `y` for `z` in
/// Germany. Shortcuts registered with macOS mean places, not letters. `None` if `c` isn't on a US
/// keyboard, or the layout isn't known (see [`keycode_for_char`]).
pub fn char_in_place_of(c: char) -> Option<char> {
    let code = ansi_keycode(c)?;
    current_table()?.char_on(code)
}

/// The identifier of the keyboard layout in use, such as `com.apple.keylayout.French`. `None` if
/// it isn't known (see [`keycode_for_char`]).
pub fn layout_id() -> Option<String> {
    current_table().map(|table| table.id.clone())
}

/// Like [`keycode_for_char`], for the installed layout with this identifier. Main thread only;
/// `None` elsewhere. For tests.
#[doc(hidden)]
pub fn keycode_in_layout(layout_id: &str, c: char) -> Option<u16> {
    main_thread::is_main().then(|| layout::installed(layout_id)).flatten()?.table().key_for(c)
}

/// Like [`char_in_place_of`], for the installed layout with this identifier. Main thread only;
/// `None` elsewhere. For tests.
#[doc(hidden)]
pub fn char_in_layout(layout_id: &str, c: char) -> Option<char> {
    main_thread::is_main().then(|| layout::installed(layout_id)).flatten()?.table().char_on(ansi_keycode(c)?)
}

fn current_table() -> Option<Arc<KeyTable>> {
    let known = LAYOUT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let known_id = known.as_ref().map(|table| table.id.clone());
    // Only a changed layout is copied and turned into a table; normally this just compares names.
    let current = main_thread::call_on_main(LAYOUT_TIMEOUT, move || layout::current_unless(known_id.as_deref()));
    match current {
        Some(layout::Current::Changed(layout)) => {
            let table = Arc::new(layout.table());
            *LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(table.clone());
            Some(table)
        }
        Some(layout::Current::Same | layout::Current::Unknown) | None => known,
    }
}

/// Which key gives which character on one layout.
struct KeyTable {
    id: String,
    with_command: HashMap<char, u16>,
    plain: HashMap<char, u16>,
}

impl KeyTable {
    fn char_on(&self, code: u16) -> Option<char> {
        let on = |keys: &HashMap<char, u16>| keys.iter().find(|(_, k)| **k == code).map(|(c, _)| *c);
        // What is printed on the key comes first; layouts for other scripts have Latin letters with ⌘.
        on(&self.plain).filter(char::is_ascii).or_else(|| on(&self.with_command)).or_else(|| on(&self.plain))
    }

    fn key_for(&self, c: char) -> Option<u16> {
        self.with_command.get(&c).or_else(|| self.plain.get(&c)).copied()
    }
}

/// Key codes of a US keyboard.
fn ansi_keycode(c: char) -> Option<u16> {
    /// Every key code from 0 with its character; `\0` for keys without one.
    const KEYS: &[u8] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.\0 `";
    if c == '\0' {
        return None;
    }
    KEYS.iter().position(|&k| char::from(k) == c.to_ascii_lowercase()).map(|i| i as u16)
}

/// Text Input Sources and `UCKeyTranslate`. The `objc2` crates don't cover them.
mod layout {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2_core_foundation::{CFArray, CFData, CFDictionary, CFRetained, CFString, CFType, Type};

    use super::KeyTable;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyInputSourceID: &'static CFString;
        static kTISPropertyUnicodeKeyLayoutData: &'static CFString;

        fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
        fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
        fn TISCreateInputSourceList(properties: Option<&CFDictionary>, include_all: u8) -> Option<NonNull<CFArray>>;
        fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> *const c_void;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const c_void,
            key_code: u16,
            action: u16,
            modifiers: u32,
            keyboard_type: u32,
            options: u32,
            dead_key_state: *mut u32,
            max_length: usize,
            length: *mut usize,
            text: *mut u16,
        ) -> i32;
        fn IsSecureEventInputEnabled() -> u8;
    }

    pub(super) fn secure_input() -> bool {
        // SAFETY: no arguments; reads a flag of the login session.
        unsafe { IsSecureEventInputEnabled() != 0 }
    }

    /// A layout's data, copied, so that it can be used on any thread.
    pub(super) struct Layout {
        id: String,
        /// `UCKeyboardLayout`, in words because it has to be aligned.
        data: Vec<u32>,
        keyboard_type: u32,
    }

    pub(super) enum Current {
        /// Still the one the caller knows.
        Same,
        Changed(Layout),
        /// macOS didn't say.
        Unknown,
    }

    /// The layout in use, unless it is the known one. Main thread only.
    pub(super) fn current_unless(known: Option<&str>) -> Current {
        // SAFETY: on the main thread, as these functions demand; both follow the Copy rule.
        let sources = unsafe {
            [
                TISCopyCurrentKeyboardLayoutInputSource().map(|s| CFRetained::from_raw(s)),
                // Some input methods have no layout of their own; this is the one behind them.
                TISCopyCurrentASCIICapableKeyboardLayoutInputSource().map(|s| CFRetained::from_raw(s)),
            ]
        };
        for source in sources.into_iter().flatten() {
            let id = source_id(&source);
            if id.is_some() && id.as_deref() == known {
                return Current::Same;
            }
            if let Some(layout) = layout_of(&source) {
                return Current::Changed(layout);
            }
        }
        Current::Unknown
    }

    /// A layout that comes with macOS, by identifier. Main thread only.
    pub(super) fn installed(id: &str) -> Option<Layout> {
        // SAFETY: on the main thread; the function follows the Create rule and returns an array of
        // input sources, which are CF objects.
        let all = unsafe {
            let array = CFRetained::from_raw(TISCreateInputSourceList(None, 1)?);
            CFRetained::cast_unchecked::<CFArray<CFType>>(array)
        };
        let source = all.iter().find(|s| source_id(s).as_deref() == Some(id))?;
        layout_of(&source)
    }

    /// Reads a property, which belongs to the source, and keeps it.
    fn property<T: objc2_core_foundation::ConcreteType>(source: &CFType, key: &CFString) -> Option<CFRetained<T>> {
        // SAFETY: `source` is an input source; the Get rule applies, so the value is retained
        // before use. Both properties read here are CF objects.
        let value = unsafe { TISGetInputSourceProperty(source, key).cast::<CFType>().as_ref() }?;
        value.retain().downcast::<T>().ok()
    }

    fn source_id(source: &CFType) -> Option<String> {
        // SAFETY: a constant string exported by Carbon.
        property::<CFString>(source, unsafe { kTISPropertyInputSourceID }).map(|id| id.to_string())
    }

    fn layout_of(source: &CFType) -> Option<Layout> {
        // SAFETY: a constant string exported by Carbon.
        let data = property::<CFData>(source, unsafe { kTISPropertyUnicodeKeyLayoutData })?.to_vec();
        let words = data.chunks(4).map(|c| {
            let mut word = [0; 4];
            word[..c.len()].copy_from_slice(c);
            u32::from_ne_bytes(word)
        });
        let data: Vec<u32> = words.collect();
        if data.is_empty() {
            return None;
        }
        // SAFETY: no arguments; a global of the main thread.
        let keyboard_type = u32::from(unsafe { LMGetKbdType() });
        Some(Layout { id: source_id(source)?, data, keyboard_type })
    }

    impl Layout {
        /// Tries every key, with ⌘ and without.
        pub(super) fn table(&self) -> KeyTable {
            /// `cmdKey`, shifted down the way `UCKeyTranslate` wants modifiers.
            const COMMAND: u32 = 0x0100 >> 8;

            let keys = |modifiers| {
                let mut keys = HashMap::new();
                for code in 0..128 {
                    if let Some(c) = self.translate(code, modifiers) {
                        // The first key wins: the main ones have lower codes than the keypad.
                        keys.entry(c).or_insert(code);
                    }
                }
                keys
            };
            KeyTable { id: self.id.clone(), with_command: keys(COMMAND), plain: keys(0) }
        }

        /// The single visible character a key gives.
        fn translate(&self, code: u16, modifiers: u32) -> Option<char> {
            /// `kUCKeyActionDisplay`: what is printed on the key.
            const DISPLAY: u16 = 3;
            /// `kUCKeyTranslateNoDeadKeysMask`
            const NO_DEAD_KEYS: u32 = 1;

            let mut dead_keys = 0;
            let mut length = 0;
            let mut text = [0u16; 4];
            // SAFETY: `data` is a complete, aligned copy of a UCKeyboardLayout, which is only
            // read; the other pointers are valid for the call, `text` for `text.len()` units.
            let status = unsafe {
                UCKeyTranslate(
                    self.data.as_ptr().cast(),
                    code,
                    DISPLAY,
                    modifiers,
                    self.keyboard_type,
                    NO_DEAD_KEYS,
                    &raw mut dead_keys,
                    text.len(),
                    &raw mut length,
                    text.as_mut_ptr(),
                )
            };
            if status != 0 {
                return None;
            }
            let text = String::from_utf16(text.get(..length)?).ok()?;
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_control() => c.to_lowercase().next(),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing here posts an event. The keyboard layouts are tested in tests/main_thread.rs.

    fn text(s: &str) -> Stroke {
        Stroke::Text(s.encode_utf16().collect())
    }

    fn flags(event: &CGEvent) -> CGEventFlags {
        CGEvent::flags(Some(event))
    }

    fn field(event: &CGEvent, field: CGEventField) -> i64 {
        CGEvent::integer_value_field(Some(event), field)
    }

    #[test]
    fn mark_spells_the_name() {
        assert_eq!(&EVENT_MARK.to_be_bytes()[2..], b"SAURON");
    }

    #[test]
    fn modifier_flags_round_trip() {
        for bits in 0..16 {
            let mods = Mods::from_bits(bits).unwrap();
            assert_eq!(mods_from_flags(flags_from_mods(mods)), mods);
        }
        let paste = flags_from_mods(Mods::CMD);
        assert!(paste.contains(CGEventFlags::MaskCommand));
        assert_eq!(paste.bits() & 0xFF, 0x08, "the left Command key");
        // Caps lock and fn aren't modifiers for our purposes.
        assert_eq!(mods_from_flags(CGEventFlags::MaskAlphaShift | CGEventFlags::MaskSecondaryFn), Mods::empty());
    }

    #[test]
    fn key_presses_are_complete() {
        let source = event_source();
        assert!(source.is_some());
        for (code, mods) in [(V, Mods::CMD), (V, Mods::empty()), (LEFT, Mods::SHIFT | Mods::OPTION)] {
            let [down, up] = key_press(source.as_deref(), code, mods).unwrap();
            assert_eq!(CGEvent::r#type(Some(&down)), objc2_core_graphics::CGEventType::KeyDown);
            assert_eq!(CGEvent::r#type(Some(&up)), objc2_core_graphics::CGEventType::KeyUp);
            for event in [&down, &up] {
                assert_eq!(field(event, CGEventField::KeyboardEventKeycode), i64::from(code));
                assert_eq!(field(event, CGEventField::EventSourceUserData), EVENT_MARK);
                assert_eq!(mods_from_flags(flags(event)), mods, "exactly ours, whatever is held");
            }
        }
        // Arrow keys keep the flags real ones have.
        let [down, _] = key_press(None, LEFT, Mods::empty()).unwrap();
        assert!(flags(&down).contains(CGEventFlags::MaskSecondaryFn | CGEventFlags::MaskNumericPad));
        assert_eq!(field(&down, CGEventField::EventSourceUserData), EVENT_MARK, "also without a source");
    }

    #[test]
    fn text_presses_carry_the_text() {
        let units: Vec<u16> = "aé😀".encode_utf16().collect();
        for event in text_press(event_source().as_deref(), &units).unwrap() {
            let mut buffer = [0u16; 32];
            let mut length = 0;
            // SAFETY: the buffer has as many units as we say.
            unsafe {
                CGEvent::keyboard_get_unicode_string(
                    Some(&event),
                    buffer.len() as _,
                    &raw mut length,
                    buffer.as_mut_ptr(),
                );
            }
            assert_eq!(&buffer[..length as usize], units);
            assert_eq!(field(&event, CGEventField::EventSourceUserData), EVENT_MARK);
            assert_eq!(mods_from_flags(flags(&event)), Mods::empty());
        }
    }

    #[test]
    fn text_is_cut_into_pieces_of_twenty() {
        assert_eq!(strokes(""), []);
        assert_eq!(strokes("short"), [text("short")]);
        let twenty = "x".repeat(20);
        assert_eq!(strokes(&twenty), [text(&twenty)]);
        assert_eq!(strokes(&format!("{twenty}y")), [text(&twenty), text("y")]);
        let long = "The quick brown fox jumps over the lazy dog. ".repeat(5);
        let pieces = strokes(&long);
        assert_eq!(pieces.len(), long.len().div_ceil(20));
        assert_eq!(join(&pieces), long);
    }

    /// Puts strokes back together, checking that each is valid text of the right size.
    fn join(strokes: &[Stroke]) -> String {
        strokes
            .iter()
            .map(|s| match s {
                Stroke::Text(units) => {
                    assert!((1..=MAX_UNITS).contains(&units.len()), "{units:?}");
                    String::from_utf16(units).expect("no halves of characters")
                }
                Stroke::Key(RETURN) => "\n".into(),
                Stroke::Key(TAB) => "\t".into(),
                Stroke::Key(other) => panic!("key {other}"),
            })
            .collect()
    }

    #[test]
    fn characters_are_not_cut_in_half() {
        // Nineteen units, then one that takes two.
        let s = format!("{}😀!", "x".repeat(19));
        assert_eq!(strokes(&s), [text(&"x".repeat(19)), text("😀!")]);
        let emoji = "😀".repeat(25);
        assert_eq!(join(&strokes(&emoji)), emoji);
        // A family (11 units) that would straddle the boundary moves to the next event whole.
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let s = format!("{}{family}", "x".repeat(15));
        assert_eq!(strokes(&s), [text(&"x".repeat(15)), text(family)]);
        // An accent stays with its letter.
        let s = format!("{}e\u{301}", "x".repeat(19));
        assert_eq!(strokes(&s), [text(&"x".repeat(19)), text("e\u{301}")]);
        // More accents than fit into an event: cut, but nothing is lost.
        let s = format!("ab{}", "\u{301}".repeat(50));
        assert_eq!(join(&strokes(&s)), s);
        let flags = "🇩🇪🇫🇷🇯🇵🇺🇸🇧🇷🇮🇳";
        assert_eq!(join(&strokes(flags)), flags);
    }

    #[test]
    fn line_breaks_and_tabs_are_keys() {
        assert_eq!(strokes("a\nb"), [text("a"), Stroke::Key(RETURN), text("b")]);
        assert_eq!(strokes("a\r\nb\rc"), [text("a"), Stroke::Key(RETURN), text("b"), Stroke::Key(RETURN), text("c")]);
        assert_eq!(strokes("\n\n\t"), [Stroke::Key(RETURN), Stroke::Key(RETURN), Stroke::Key(TAB)]);
        let s = format!("{}\n{}", "x".repeat(20), "y".repeat(21));
        assert_eq!(join(&strokes(&s)), s);
    }

    #[test]
    fn media_key_encoding() {
        assert_eq!(media_data(MediaKey::PlayPause, MEDIA_DOWN), 0x10_0A00);
        assert_eq!(media_data(MediaKey::PlayPause, MEDIA_UP), 0x10_0B00);
        assert_eq!(media_data(MediaKey::Next, MEDIA_DOWN), 0x11_0A00);
        assert_eq!(media_data(MediaKey::Previous, MEDIA_DOWN), 0x12_0A00);
        assert_eq!(media_data(MediaKey::VolumeUp, MEDIA_DOWN), 0x0A00);
        assert_eq!(media_data(MediaKey::VolumeDown, MEDIA_UP), 0x1_0B00);
        assert_eq!(media_data(MediaKey::Mute, MEDIA_DOWN), 0x7_0A00);
    }

    #[test]
    fn media_presses_are_system_events() {
        /// `NX_SYSDEFINED`
        const SYSTEM_DEFINED: u32 = 14;
        for event in media_press(MediaKey::PlayPause).unwrap() {
            assert_eq!(CGEvent::r#type(Some(&event)).0, SYSTEM_DEFINED);
            assert_eq!(field(&event, CGEventField::EventSourceUserData), EVENT_MARK);
            // Back through AppKit: the payload survived.
            let ns = NSEvent::eventWithCGEvent(&event).unwrap();
            assert_eq!(ns.subtype().0, 8);
            assert_eq!(ns.data1() >> 16, MediaKey::PlayPause.code());
        }
    }

    #[test]
    fn us_key_codes() {
        for (c, code) in [('a', A), ('x', X), ('c', C), ('v', V), ('V', V), (' ', SPACE), ('1', 18), ('0', 29)] {
            assert_eq!(ansi_keycode(c), Some(code), "{c}");
        }
        for (c, code) in [
            ('q', 12),
            ('h', 4),
            ('g', 5),
            ('b', 11),
            ('l', 37),
            ('\\', 42),
            ('m', 46),
            ('.', 47),
            ('`', 50),
            ('/', 44),
        ] {
            assert_eq!(ansi_keycode(c), Some(code), "{c}");
        }
        for c in ['\0', 'é', '€', '\n', '?'] {
            assert_eq!(ansi_keycode(c), None, "{c:?}");
        }
    }

    #[test]
    fn without_a_main_loop_the_us_layout_is_assumed() {
        // Test threads can't ask for the layout; this must not hang or crash.
        let t = Instant::now();
        assert_eq!(keycode_for_char('v'), Some(V));
        assert_eq!(keycode_for_char('€'), None);
        assert_eq!(layout_id(), None);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn keyboard_state_can_be_read() {
        let _ = (modifiers_down(), secure_input());
        let t = Instant::now();
        wait_for_modifiers_up(Duration::from_millis(30));
        assert!(t.elapsed() < Duration::from_secs(1));
    }
}
