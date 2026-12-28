//! Background refresh of `inline` script commands.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::runner::{Notify, RunHandle, RunOptions, run};
use super::{MIN_REFRESH_TIME, ScriptCommand};
use crate::util::lock;

/// Options for [`InlineRefresher::new`].
#[derive(Clone)]
pub struct RefresherOptions {
    /// Per-run timeout (also capped at the script's own `refreshTime`).
    pub timeout: Duration,
    /// Called whenever a cached line changes (e.g. to request a repaint).
    pub notify: Option<Notify>,
    /// Lower bound for refresh intervals. Defaults to [`MIN_REFRESH_TIME`]; tests
    /// lower it.
    pub min_interval: Duration,
}

impl Default for RefresherOptions {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(30), notify: None, min_interval: MIN_REFRESH_TIME }
    }
}

impl std::fmt::Debug for RefresherOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefresherOptions")
            .field("timeout", &self.timeout)
            .field("notify", &self.notify.is_some())
            .field("min_interval", &self.min_interval)
            .finish()
    }
}

/// The cached output of one inline script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineOutput {
    /// First non-empty stdout line, ANSI-stripped; or an error description.
    pub text: String,
    /// The same line with ANSI sequences kept, for [`crate::ansi::parse`].
    pub raw: String,
    /// `false` when the script failed, timed out, or could not be started.
    pub ok: bool,
    /// The interpreter's exit code, when it ran to completion.
    pub exit_code: Option<i32>,
    /// When this entry was produced.
    pub updated_at: Instant,
}

#[derive(Default)]
struct State {
    commands: HashMap<String, ScriptCommand>,
    due: HashMap<String, Instant>,
    cache: HashMap<String, InlineOutput>,
}

struct Inner {
    state: Mutex<State>,
    wake: Condvar,
    generation: AtomicU64,
    stopped: AtomicBool,
    options: RefresherOptions,
}

/// Runs `inline` scripts on their `refreshTime` schedule (and once right after
/// they are registered) on a dedicated thread, caching each script's first output
/// line. Poll [`InlineRefresher::generation`] cheaply to find out whether anything
/// changed, then [`InlineRefresher::get`] the lines you display.
pub struct InlineRefresher {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl InlineRefresher {
    /// Starts the refresher thread. Nothing runs until [`set_commands`](Self::set_commands).
    pub fn new(options: RefresherOptions) -> Self {
        let inner = Arc::new(Inner {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            options,
        });
        let worker = Arc::clone(&inner);
        let thread = std::thread::Builder::new().name("sauron-inline-refresh".into()).spawn(move || worker.run()).ok();
        if thread.is_none() {
            log::error!("could not start the inline refresher thread");
            inner.stopped.store(true, Ordering::SeqCst);
        }
        Self { inner, thread: Mutex::new(thread) }
    }

    /// Replaces the tracked set. Only commands with [`ScriptCommand::auto_refreshes`]
    /// are kept; new ones run immediately, existing ones keep their schedule, and
    /// removed ones drop out of the cache.
    pub fn set_commands(&self, commands: Vec<ScriptCommand>) {
        let now = Instant::now();
        let mut changed = false;
        {
            let mut state = lock(&self.inner.state);
            let mut keep = HashSet::new();
            for command in commands.into_iter().filter(ScriptCommand::auto_refreshes) {
                let id = command.id.clone();
                if !keep.insert(id.clone()) {
                    continue;
                }
                let interval = self.interval(&command);
                match state.commands.get(&id) {
                    Some(previous) if previous.refresh_time == command.refresh_time && previous.path == command.path => {}
                    Some(_) => {
                        // Re-run soon, but never later than the new interval allows.
                        let due = state.due.entry(id.clone()).or_insert(now);
                        *due = (*due).min(now + interval);
                    }
                    None => {
                        state.due.insert(id.clone(), now);
                    }
                }
                state.commands.insert(id, command);
            }
            let removed: Vec<String> = state.commands.keys().filter(|id| !keep.contains(*id)).cloned().collect();
            for id in removed {
                state.commands.remove(&id);
                state.due.remove(&id);
                changed |= state.cache.remove(&id).is_some();
            }
        }
        if changed {
            self.bump();
        }
        self.inner.wake.notify_all();
    }

    /// Runs one tracked command as soon as possible (e.g. after the user ran it).
    pub fn refresh(&self, id: &str) {
        let mut state = lock(&self.inner.state);
        if state.commands.contains_key(id) {
            state.due.insert(id.to_owned(), Instant::now());
            self.inner.wake.notify_all();
        }
    }

    /// Runs every tracked command as soon as possible.
    pub fn refresh_all(&self) {
        let mut state = lock(&self.inner.state);
        let now = Instant::now();
        for due in state.due.values_mut() {
            *due = now;
        }
        self.inner.wake.notify_all();
    }

    /// The cached line for a command id, if it has run at least once.
    pub fn get(&self, id: &str) -> Option<InlineOutput> {
        lock(&self.inner.state).cache.get(id).cloned()
    }

    /// Increments whenever any cached line changes or is removed.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// Ids currently tracked.
    pub fn tracked(&self) -> Vec<String> {
        lock(&self.inner.state).commands.keys().cloned().collect()
    }

    /// Stops the thread, cancelling scripts in flight. Idempotent; also runs on drop.
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.wake.notify_all();
        if let Some(thread) = lock(&self.thread).take()
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = thread.join();
        }
    }

    fn interval(&self, command: &ScriptCommand) -> Duration {
        command.refresh_time.unwrap_or(MIN_REFRESH_TIME).max(self.inner.options.min_interval)
    }

    fn bump(&self) {
        self.inner.bump();
    }
}

impl Drop for InlineRefresher {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Inner {
    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(notify) = &self.options.notify {
            notify();
        }
    }

    fn run(&self) {
        while !self.stopped.load(Ordering::SeqCst) {
            let now = Instant::now();
            let due: Vec<ScriptCommand> = {
                let mut state = lock(&self.state);
                let ready: Vec<String> = state.due.iter().filter(|(_, at)| **at <= now).map(|(id, _)| id.clone()).collect();
                if ready.is_empty() {
                    // Sleep until the next deadline (or until woken); the guard is
                    // released by the wait and dropped right after.
                    match state.due.values().min().copied() {
                        Some(next) => drop(self.wake.wait_timeout(state, next.saturating_duration_since(now))),
                        None => drop(self.wake.wait(state)),
                    }
                    continue;
                }
                // Push the deadline out so a slow script is not re-queued while running.
                for id in &ready {
                    if let Some(command) = state.commands.get(id) {
                        let interval = command.refresh_time.unwrap_or(MIN_REFRESH_TIME).max(self.options.min_interval);
                        state.due.insert(id.clone(), now + interval);
                    }
                }
                ready.iter().filter_map(|id| state.commands.get(id).cloned()).collect()
            };
            self.run_batch(due);
        }
    }

    /// Starts every due script, then collects results as they finish.
    fn run_batch(&self, commands: Vec<ScriptCommand>) {
        // Scripts that run by themselves should find the user's tools from the first time on.
        crate::os::settle_path();
        let mut handles: Vec<(ScriptCommand, RunHandle, Duration)> = Vec::new();
        for command in commands {
            let interval = command.refresh_time.unwrap_or(MIN_REFRESH_TIME).max(self.options.min_interval);
            let timeout = self.options.timeout.min(interval).max(Duration::from_millis(100));
            match run(&command, &[], RunOptions { timeout, env: Vec::new(), notify: None }) {
                Ok(handle) => handles.push((command, handle, timeout)),
                Err(e) => {
                    log::warn!("inline script {:?}: {e}", command.title);
                    self.store(&command.id, InlineOutput {
                        text: e.to_string(),
                        raw: e.to_string(),
                        ok: false,
                        exit_code: None,
                        updated_at: Instant::now(),
                    });
                }
            }
        }
        for (command, handle, timeout) in handles {
            let deadline = Instant::now() + timeout + Duration::from_secs(5);
            let result = loop {
                if self.stopped.load(Ordering::SeqCst) {
                    handle.cancel();
                }
                if let Some(result) = handle.wait_timeout(Duration::from_millis(50)) {
                    break Some(result);
                }
                if Instant::now() > deadline {
                    handle.cancel();
                    break handle.wait_timeout(Duration::from_secs(2));
                }
            };
            let Some(result) = result else {
                log::warn!("inline script {:?} did not finish after cancel", command.title);
                continue;
            };
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            let ok = result.success();
            let text = if ok {
                result.first_line().unwrap_or_default()
            } else {
                result.first_line().or_else(|| result.error_line()).unwrap_or_default()
            };
            let raw = result.first_raw_line().map(str::to_owned).unwrap_or_else(|| text.clone());
            self.store(&command.id, InlineOutput { text, raw, ok, exit_code: result.exit_code, updated_at: Instant::now() });
        }
    }

    fn store(&self, id: &str, output: InlineOutput) {
        let changed = {
            let mut state = lock(&self.state);
            if !state.commands.contains_key(id) {
                return; // removed while running
            }
            let changed = state.cache.get(id).is_none_or(|old| old.text != output.text || old.ok != output.ok);
            state.cache.insert(id.to_owned(), output);
            changed
        };
        if changed {
            self.bump();
        }
    }
}
