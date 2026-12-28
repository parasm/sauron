//! The macOS half of the platform layer. Window handles, app names, coordinates and
//! permissions follow `docs/MACOS.md`; low-level plumbing comes from `sauron-mac`.

pub mod apps;
pub mod autostart;
pub mod deeplink;
pub mod instance;
pub mod media;
pub mod processes;
pub mod selection;
pub mod shell;
pub mod stats;
pub mod system;
pub mod window;

use std::sync::OnceLock;

/// The app bundle's identifier (must match `packaging/macos/Info.plist`).
pub const BUNDLE_ID: &str = "io.github.parasm.sauron";

/// Keeps macOS from slowing Sauron down while its window is hidden ("App Nap"): the global
/// hotkey has to answer at once, and clipboard history and automations go on in the background.
/// The Mac may still go to sleep as usual. Lasts until the process ends.
pub fn stay_responsive() {
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
    let reason = NSString::from_str("Waiting for the hotkey");
    let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &reason);
    // Ending the activity, or dropping this object, would let App Nap back in.
    std::mem::forget(activity);
}

/// Something the user asked for didn't happen, found out after the Eye had closed.
#[derive(Debug)]
pub enum Problem {
    /// What went wrong, in words for the user.
    Failed(String),
    /// Sauron isn't allowed to press the media keys.
    NoMediaKeys,
}

type Reporter = Box<dyn Fn(Problem) + Send + Sync>;
static REPORTER: OnceLock<Reporter> = OnceLock::new();

/// Sets who hears about problems. The first one stays.
pub fn on_problem(tell: impl Fn(Problem) + Send + Sync + 'static) {
    let _ = REPORTER.set(Box::new(tell));
}

/// Tells the user about a problem. Any thread.
pub fn report(problem: Problem) {
    match REPORTER.get() {
        Some(tell) => tell(problem),
        None => log::debug!("nobody to tell: {problem:?}"),
    }
}

/// Calls `quit` when somebody asks the process to end with a signal (`kill`, the installer,
/// Ctrl+C in a terminal), so that it can put back what it changed: pointer speed, brightness. The
/// second signal ends it whatever it is doing.
pub fn on_terminate(quit: impl FnOnce() + Send + 'static) {
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};

    static PIPE: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn on_signal(_signal: libc::c_int) {
        // SAFETY: one of the few functions allowed here; errors don't matter.
        unsafe { libc::write(PIPE.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
    }

    let Ok((mut read, write)) = std::io::pipe() else { return };
    PIPE.store(write.into_raw_fd(), Ordering::Relaxed);
    let set = |handler: libc::sighandler_t| {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: a handler function, not SIG_IGN, which the scripts Sauron starts would inherit.
            unsafe { libc::signal(signal, handler) };
        }
    };
    set(on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    let _ = std::thread::Builder::new().name("sauron-signals".into()).spawn(move || {
        if read.read_exact(&mut [0]).is_ok() {
            set(libc::SIG_DFL);
            quit();
        }
    });
}

/// COM exists only on Windows; worker threads shared by both platforms hold this anyway.
pub struct ComGuard;

impl ComGuard {
    pub fn init() -> Self {
        Self
    }
}
