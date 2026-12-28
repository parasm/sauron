//! Single-instance guard, and the ways another process can summon the running Eye:
//!
//! - opening `Sauron.app` again (Finder, Dock, `open -a Sauron`): macOS doesn't start a second
//!   process but sends the running one a "reopen" Apple event;
//! - opening a `sauron://` link: a "get URL" Apple event;
//! - starting the executable directly (`sauron --deeplink …`): the second process sees the lock,
//!   posts a distributed notification and exits.
//!
//! The lock is scoped to the data directory, so a dev build pointed at another
//! `SAURON_DATA_DIR` runs independently of the installed copy.

use std::cell::OnceCell;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationDidBecomeActiveNotification;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter,
    NSString,
};

use crate::platform::{deeplink, paths};

/// Holds the lock file; the lock goes away with the process, however it ends.
pub struct InstanceGuard {
    _lock: File,
}

const fn code(c: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*c)
}
const CORE_EVENT_CLASS: u32 = code(b"aevt");
const REOPEN_APPLICATION: u32 = code(b"rapp");
const INTERNET_EVENT_CLASS: u32 = code(b"GURL");
const GET_URL: u32 = code(b"GURL");
const DIRECT_OBJECT: u32 = code(b"----");

type Callback = Box<dyn Fn() + Send>;
/// Set once the app can show itself.
static ON_SUMMON: Mutex<Option<Callback>> = Mutex::new(None);
/// Somebody asked before that (a link that launched Sauron).
static SUMMONED_EARLY: AtomicBool = AtomicBool::new(false);

fn summon() {
    match ON_SUMMON.lock() {
        Ok(f) if f.is_some() => {
            super::window::wake();
            f.as_ref().expect("checked")();
        }
        _ => SUMMONED_EARLY.store(true, Ordering::SeqCst),
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class doesn't implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SauronAppleEvents"]
    struct AppleEvents;

    unsafe impl NSObjectProtocol for AppleEvents {}

    impl AppleEvents {
        #[unsafe(method(getURL:withReplyEvent:))]
        fn get_url(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            let url = event.paramDescriptorForKeyword(DIRECT_OBJECT).and_then(|d| d.stringValue());
            if let Some(url) = url {
                deeplink::arrived(&url.to_string());
                summon();
            }
        }

        #[unsafe(method(reopen:withReplyEvent:))]
        fn reopen(&self, _event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            summon();
        }
    }
);

thread_local! {
    /// The Apple event manager doesn't retain its handlers.
    static HANDLER: OnceCell<Retained<AppleEvents>> = const { OnceCell::new() };
}

fn handle_event(selector: objc2::runtime::Sel, class: u32, id: u32) {
    let Some(mtm) = MainThreadMarker::new() else {
        log::error!("Apple events can only be handled on the main thread");
        return;
    };
    HANDLER.with(|cell| {
        let handler = cell.get_or_init(|| {
            let this = AppleEvents::alloc(mtm).set_ivars(());
            // SAFETY: plain NSObject initialiser.
            unsafe { msg_send![super(this), init] }
        });
        // SAFETY: both selectors take (event, reply) and the handler lives as long as the thread.
        unsafe {
            NSAppleEventManager::sharedAppleEventManager()
                .setEventHandler_andSelector_forEventClass_andEventID(handler, selector, class, id);
        }
    });
}

fn summon_notification() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let dir = paths::data_dir().to_string_lossy().to_lowercase();
        // FNV-1a: short, stable, and good enough to separate data folders.
        let hash = dir.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        format!("{}.summon.{hash:016x}", super::BUNDLE_ID)
    })
}

/// Returns `None` when another Sauron (using the same data folder) is already running.
pub fn acquire() -> Option<InstanceGuard> {
    let path = paths::data_dir().join("instance.lock");
    let lock = match File::options().create(true).truncate(false).write(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            log::error!("could not open {}: {e}", path.display());
            return None;
        }
    };
    // SAFETY: a valid descriptor owned by `lock`.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    // A link that launches Sauron is delivered as soon as the event loop starts.
    handle_event(sel!(getURL:withReplyEvent:), INTERNET_EVENT_CLASS, GET_URL);
    Some(InstanceGuard { _lock: lock })
}

/// Asks the running instance to show itself.
pub fn summon_existing() {
    let center = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: no user info. Delivered immediately, because the receiver is not the active app.
    unsafe {
        center.postNotificationName_object_userInfo_deliverImmediately(&NSString::from_str(summon_notification()), None, None, true);
    }
}

/// Calls `on_summon` whenever somebody asks Sauron to show itself. Main thread, after the
/// event loop has started (AppKit installs its own "reopen" handler while launching).
pub fn listen_for_summon(on_summon: impl Fn() + Send + 'static) {
    if let Ok(mut f) = ON_SUMMON.lock() {
        *f = Some(Box::new(on_summon));
    }
    handle_event(sel!(reopen:withReplyEvent:), CORE_EVENT_CLASS, REOPEN_APPLICATION);
    let block = block2::RcBlock::new(|_: NonNull<NSNotification>| summon());
    let center = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: the block is Send (it captures nothing) and notifications have the declared type.
    let observer: Retained<ProtocolObject<dyn NSObjectProtocol>> =
        unsafe { center.addObserverForName_object_queue_usingBlock(Some(&NSString::from_str(summon_notification())), None, None, &block) };
    std::mem::forget(observer); // observed for as long as Sauron runs
    if SUMMONED_EARLY.swap(false, Ordering::SeqCst) {
        summon();
    }
}

/// Calls `on_activation` whenever Sauron becomes the active app, by Cmd+Tab for example, for which
/// macOS sends no "reopen" event. Also when Sauron activates itself.
pub fn listen_for_activation(on_activation: impl Fn() + 'static) {
    let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| on_activation());
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: a constant exported by AppKit. Without a queue the block runs where the notification
    // is posted, which for this one is the main thread, where this is called too.
    let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSApplicationDidBecomeActiveNotification), None, None, &block) };
    std::mem::forget(observer);
}
