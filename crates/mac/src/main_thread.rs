//! Running code on the main thread, where AppKit and the keyboard-layout APIs insist on being
//! called.
//!
//! In the app the main thread runs winit's event loop, which serves the main dispatch queue. In
//! tests and command-line tools nothing does; [`run_loop_running`] tells the two apart so that
//! nobody waits for a closure that will never run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::CFRunLoop;

/// Whether this is the main thread.
pub fn is_main() -> bool {
    // SAFETY: no arguments, no preconditions.
    unsafe { libc::pthread_main_np() != 0 }
}

/// Set once the main run loop has been seen at work.
static SEEN_RUNNING: AtomicBool = AtomicBool::new(false);

/// Whether the main thread runs a run loop, i.e. whether closures sent to it will be run. Can be
/// called from any thread. Stays `true` once it was, and takes a few milliseconds while it isn't.
pub fn run_loop_running() -> bool {
    static PROBE: Once = Once::new();
    /// `NSApplication` leaves its run loop for every event it handles, so a single look isn't
    /// enough to say that there is none.
    const LOOKS: u32 = 5;

    if SEEN_RUNNING.load(Ordering::Relaxed) {
        return true;
    }
    // Settles the question for good if the loop starts, or is only busy now.
    PROBE.call_once(|| run_on_main(|| SEEN_RUNNING.store(true, Ordering::Relaxed)));
    for look in 0..LOOKS {
        if look > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        if CFRunLoop::main().is_some_and(|main| main.current_mode().is_some()) {
            SEEN_RUNNING.store(true, Ordering::Relaxed);
        }
        if SEEN_RUNNING.load(Ordering::Relaxed) {
            return true;
        }
    }
    false
}

/// Runs `f` on the main thread, soon. Returns at once, also when called on the main thread
/// (`f` then runs after the current event). `f` never runs if the main run loop never runs.
///
/// A panic in `f` aborts the process, because it can't unwind through the system's run loop.
pub fn run_on_main(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || autoreleasepool(|_| f()));
}

/// Runs `f` on the main thread and waits for its result, but no longer than `timeout`.
///
/// On the main thread `f` simply runs. Elsewhere `None` means the main run loop isn't running or
/// was busy for too long; in that case `f` may be skipped or may still finish later, unseen, so it
/// must not rely on its result being used.
///
/// A panic in `f` aborts the process unless this is the main thread already.
pub fn call_on_main<R: Send + 'static>(timeout: Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    if is_main() {
        return Some(autoreleasepool(|_| f()));
    }
    if !run_loop_running() {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let abandoned = Arc::new(AtomicBool::new(false));
    let skip = abandoned.clone();
    run_on_main(move || {
        if !skip.load(Ordering::Acquire) {
            let _ = tx.send(f());
        }
    });
    let result = rx.recv_timeout(timeout).ok();
    if result.is_none() {
        abandoned.store(true, Ordering::Release);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    // The cases with a running main loop are in tests/main_thread.rs, which owns its main thread.

    #[test]
    fn test_threads_are_not_the_main_thread() {
        assert!(!is_main());
    }

    #[test]
    fn nobody_waits_for_a_run_loop_that_does_not_run() {
        assert!(!run_loop_running(), "the test harness doesn't run a CFRunLoop");
        let t = Instant::now();
        assert_eq!(call_on_main(Duration::from_secs(5), || 1), None);
        assert!(t.elapsed() < Duration::from_secs(1), "returned at once: {:?}", t.elapsed());
    }
}
