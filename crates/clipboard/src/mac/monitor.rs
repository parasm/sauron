//! The clipboard monitor thread. macOS doesn't announce clipboard changes, so it compares the
//! change count four times a second; one look takes about 50 µs.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::Error;

/// Time between looks at the change count.
const POLL: Duration = Duration::from_millis(250);
/// Apps empty the clipboard first and then fill it, sometimes in several steps; wait for the
/// burst to end.
const DEBOUNCE: Duration = Duration::from_millis(60);
/// How often the debounce may start over before the content is looked at regardless.
const MAX_BURSTS: u32 = 5;
/// How often to come back to content that isn't complete yet.
pub(super) const ATTEMPTS: u32 = 5;
/// How long dropping the monitor waits for its thread. The thread can hang in another app that
/// was asked for its data and doesn't answer; it is then left behind.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// What the handler is told about the content it is called for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    /// It is still that of the start.
    pub initial: bool,
    /// The monitor won't come back to it, even if it isn't complete.
    pub last: bool,
}

/// Why the thread woke up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Time,
    Poke,
    Stop,
}

#[derive(Default)]
struct Flags {
    stop: bool,
    poke: bool,
    /// Set by the thread when it is done.
    ended: bool,
}

/// What the monitor and its thread tell each other.
#[derive(Default)]
struct Signal {
    flags: Mutex<Flags>,
    changed: Condvar,
}

impl Signal {
    fn lock(&self) -> MutexGuard<'_, Flags> {
        self.flags.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn send(&self, f: impl FnOnce(&mut Flags)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Wake {
        let mut flags = self.wait_while(timeout, |f| !f.stop && !f.poke);
        if flags.stop {
            Wake::Stop
        } else if std::mem::take(&mut flags.poke) {
            Wake::Poke
        } else {
            Wake::Time
        }
    }

    fn wait_while(&self, timeout: Duration, condition: impl FnMut(&mut Flags) -> bool) -> MutexGuard<'_, Flags> {
        self.changed.wait_timeout_while(self.lock(), timeout, condition).unwrap_or_else(|p| p.into_inner()).0
    }
}

/// Reports the end of the thread, also when it panics.
struct Ending(Arc<Signal>);

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.send(|f| f.ended = true);
    }
}

/// A running monitor thread; stopped on drop.
pub(crate) struct Monitor {
    signal: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl Monitor {
    /// Starts the thread. `poll` returns the change count. `on_change` runs on the monitor thread
    /// after each (debounced) change, or a [`poke`](Self::poke). When it returns `true` the content
    /// wasn't complete, and it is called again shortly, a few times at most ([`Look::last`]).
    pub fn spawn(
        poll: impl FnMut() -> i64 + Send + 'static,
        on_change: impl FnMut(Look) -> bool + Send + 'static,
    ) -> Result<Self, Error> {
        let signal = Arc::new(Signal::default());
        let thread = std::thread::Builder::new()
            .name("sauron-clipboard-monitor".into())
            .spawn({
                let ending = Ending(signal.clone());
                move || run(&ending.0, poll, on_change)
            })
            .map_err(|e| Error::Thread(e.to_string()))?;
        Ok(Self { signal, thread: Some(thread) })
    }

    /// Asks the monitor to look at the clipboard as if it had just changed.
    pub fn poke(&self) {
        self.signal.send(|f| f.poke = true);
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.signal.send(|f| f.stop = true);
        if !self.signal.wait_while(STOP_TIMEOUT, |f| !f.ended).ended {
            log::warn!("clipboard: the monitor is waiting for another app; leaving it behind");
        } else if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(signal: &Signal, mut poll: impl FnMut() -> i64, mut on_change: impl FnMut(Look) -> bool) {
    let first = poll();
    let mut seen = first;
    let mut attempts = 0;
    loop {
        let wake = signal.wait(POLL);
        if wake == Wake::Stop {
            return;
        }
        let mut count = poll();
        if count != seen || wake == Wake::Poke {
            attempts = ATTEMPTS;
        }
        if attempts == 0 {
            continue;
        }
        for _ in 0..MAX_BURSTS {
            if signal.wait(DEBOUNCE) == Wake::Stop {
                return;
            }
            let before = std::mem::replace(&mut count, poll());
            if count == before {
                break;
            }
        }
        if count != seen {
            // Something new came during the wait, perhaps that of the last attempt at the old.
            attempts = ATTEMPTS;
        }
        seen = count;
        attempts -= 1;
        if !on_change(Look { initial: count == first, last: attempts == 0 }) {
            attempts = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use std::sync::mpsc::channel;
    use std::time::Instant;

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A monitor on a counter, and what its handler was told.
    fn monitor(answer: bool) -> (Arc<AtomicI64>, Arc<Mutex<Vec<Look>>>, Monitor) {
        let (count, calls) = (Arc::new(AtomicI64::new(7)), Arc::new(Mutex::new(Vec::new())));
        let (c, k) = (count.clone(), calls.clone());
        let monitor = Monitor::spawn(
            move || c.load(Ordering::SeqCst),
            move |look| {
                k.lock().unwrap().push(look);
                answer
            },
        )
        .unwrap();
        (count, calls, monitor)
    }

    #[test]
    fn changes_and_pokes_reach_the_handler() {
        const FIRST: Look = Look { initial: true, last: false };
        const SECOND: Look = Look { initial: false, last: false };
        let (count, calls, monitor) = monitor(false);
        std::thread::sleep(POLL + DEBOUNCE * 2);
        assert!(calls.lock().unwrap().is_empty(), "nothing changed");
        monitor.poke();
        wait_until("poke", || *calls.lock().unwrap() == [FIRST]);
        count.fetch_add(1, Ordering::SeqCst);
        wait_until("change", || *calls.lock().unwrap() == [FIRST, SECOND]);
        std::thread::sleep(POLL * 2);
        assert_eq!(calls.lock().unwrap().len(), 2, "one call per change");
        drop(monitor);
        count.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(POLL * 2);
        assert_eq!(calls.lock().unwrap().len(), 2, "stopped");
    }

    #[test]
    fn bursts_are_one_change() {
        let (count, calls, _monitor) = monitor(false);
        for _ in 0..10 {
            count.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
        }
        wait_until("change", || !calls.lock().unwrap().is_empty());
        std::thread::sleep(POLL * 2);
        // The burst takes 100 ms or a little more, so at most one look falls into it.
        assert!(calls.lock().unwrap().len() <= 2, "{:?}", calls.lock().unwrap());
    }

    #[test]
    fn incomplete_content_is_retried_but_not_forever() {
        let (_count, calls, monitor) = monitor(true);
        monitor.poke();
        wait_until("retries", || calls.lock().unwrap().len() == ATTEMPTS as usize);
        std::thread::sleep((POLL + DEBOUNCE) * 2);
        let last: Vec<bool> = calls.lock().unwrap().iter().map(|look| look.last).collect();
        assert_eq!(last, [false, false, false, false, true], "the handler knows when it is over");
    }

    /// The clipboard was emptied, and the next copy comes while the monitor takes its last look.
    #[test]
    fn a_change_during_the_last_attempt_gets_all_of_its_own() {
        let looks = Arc::new(Mutex::new(Vec::new()));
        let l = looks.clone();
        let mut polls = 0;
        let monitor = Monitor::spawn(
            move || {
                polls += 1;
                // One poll at the start, then two for each attempt: this is in the middle of the last.
                if polls <= 2 * ATTEMPTS { 7 } else { 8 }
            },
            move |look| {
                l.lock().unwrap().push(look);
                true
            },
        )
        .unwrap();
        monitor.poke();
        let all = (ATTEMPTS - 1 + ATTEMPTS) as usize;
        wait_until("retries", || looks.lock().unwrap().len() == all);
        let looks = looks.lock().unwrap();
        assert!(looks[..4].iter().all(|l| *l == Look { initial: true, last: false }), "{looks:?}");
        assert!(looks[4..all - 1].iter().all(|l| *l == Look { initial: false, last: false }), "{looks:?}");
        assert_eq!(looks[all - 1], Look { initial: false, last: true });
    }

    #[test]
    fn stopping_is_quick_and_does_not_wait_for_a_hanging_app() {
        let (_count, _calls, idle) = monitor(false);
        let t = Instant::now();
        drop(idle);
        assert!(t.elapsed() < Duration::from_millis(200), "{:?}", t.elapsed());

        let (release, hang) = channel::<()>();
        let entered = Arc::new(AtomicU32::new(0));
        let e = entered.clone();
        let monitor = Monitor::spawn(
            || 1,
            move |_| {
                e.store(1, Ordering::SeqCst);
                let _ = hang.recv();
                false
            },
        )
        .unwrap();
        monitor.poke();
        wait_until("handler", || entered.load(Ordering::SeqCst) == 1);
        let t = Instant::now();
        drop(monitor);
        assert!(t.elapsed() >= STOP_TIMEOUT && t.elapsed() < STOP_TIMEOUT * 2, "{:?}", t.elapsed());
        drop(release);
    }
}
