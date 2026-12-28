//! What the hook thread remembers from one keystroke to the next, the same on both systems: the
//! settings and keywords in force, the application in front, and the [`Matcher`] with the word
//! being typed. The system-specific modules turn their key events into calls on a [`Tracker`].
//!
//! Everything here runs inside the hook callback and must stay fast: no I/O and no blocking.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;

use super::matcher::{Input, Matcher};
use super::{Job, Shared, os};

/// What we know about the foreground window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Foreground {
    /// The window handle as an integer (0 when there is none). On macOS the `CGWindowID`, or
    /// `-(process id)` for an application without an ordinary window.
    pub hwnd: isize,
    /// Owning process id.
    pub pid: u32,
    /// Owning thread id (for the keyboard layout). Always 0 on macOS, which has no such thing.
    pub thread_id: u32,
    /// Executable file name, e.g. `notepad.exe`; on macOS the app's name, e.g. `TextEdit`. Empty if
    /// it could not be read.
    pub exe: String,
    /// Whether the process runs elevated; `None` if that could not be determined, and always on
    /// macOS, where it makes no difference.
    pub elevated: Option<bool>,
}

pub(super) struct Tracker {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    matcher: Matcher,
    store_generation: Option<u64>,
    config_generation: Option<u64>,
    disabled_apps: Vec<String>,
    foreground: Foreground,
    /// Whether expansion is off there. `None` while that isn't known, to be asked with the next key.
    foreground_disabled: Option<bool>,
    was_enabled: bool,
}

impl Tracker {
    pub(super) fn new(shared: Arc<Shared>, jobs: Sender<Job>) -> Self {
        Self {
            shared,
            jobs,
            matcher: Matcher::default(),
            store_generation: None,
            config_generation: None,
            disabled_apps: Vec::new(),
            foreground: Foreground::default(),
            foreground_disabled: None,
            was_enabled: false,
        }
    }

    /// Call first for every key press. Picks up changed settings and keywords. `false` when
    /// expansion is switched off: then the key is none of our business.
    pub(super) fn begin(&mut self) -> bool {
        if !self.shared.enabled.load(Ordering::Relaxed) {
            self.was_enabled = false;
            return false;
        }
        if !self.was_enabled {
            self.was_enabled = true;
            self.matcher.reset();
        }
        self.refresh_config();
        self.refresh_keywords();
        true
    }

    /// Notes which window (on macOS: which application) the key goes to. Coming to another one
    /// starts a new word and calls `query` for the details. `false` when expansion is disabled there,
    /// or when the system can't say yet whether it is: better to miss a keyword than to follow what is
    /// typed into a password manager.
    pub(super) fn enter(&mut self, hwnd: isize, query: impl FnOnce() -> Foreground) -> bool {
        if hwnd != self.foreground.hwnd {
            self.foreground = query();
            self.foreground_disabled = None;
            self.matcher.reset();
        }
        if self.foreground_disabled.is_none() {
            self.foreground_disabled = os::app_listed(&self.foreground, &self.disabled_apps);
        }
        self.foreground_disabled == Some(false)
    }

    /// Where the last key went.
    #[cfg_attr(target_os = "macos", expect(dead_code, reason = "only Windows needs it, for the keyboard layout"))]
    pub(super) fn foreground(&self) -> &Foreground {
        &self.foreground
    }

    /// Forgets the word being typed.
    pub(super) fn reset(&mut self) {
        self.matcher.reset();
    }

    /// Hands one input to the matcher, and a match to the worker.
    pub(super) fn feed(&mut self, input: Input) {
        if let Some(expansion) = self.matcher.feed(input) {
            let job = Job {
                keyword: expansion.keyword,
                delete_chars: expansion.delete_chars,
                restore_delimiter: expansion.restore_delimiter,
                hwnd: self.foreground.hwnd,
            };
            if self.jobs.send(job).is_err() {
                log::warn!("snippets: expansion worker is gone");
            }
            self.matcher.reset();
        }
    }

    fn refresh_config(&mut self) {
        let generation = self.shared.config_generation.load(Ordering::Acquire);
        if self.config_generation == Some(generation) {
            return;
        }
        self.config_generation = Some(generation);
        let config = self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.matcher.set_config(config.matcher_config());
        self.disabled_apps = config.disabled_apps;
        self.foreground_disabled = None;
    }

    fn refresh_keywords(&mut self) {
        let generation = self.shared.store.generation();
        if self.store_generation == Some(generation) {
            return;
        }
        self.store_generation = Some(generation);
        self.matcher.set_keywords(self.shared.store.keywords().into_iter().map(|(k, _)| k));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::expander::{ExpanderConfig, ExpansionMode};
    use crate::store::{SnippetDraft, SnippetStore};

    fn tracker(config: ExpanderConfig) -> (Tracker, Arc<Shared>, Receiver<Job>) {
        let store = SnippetStore::in_memory();
        store.create(SnippetDraft::new("Signature", "Best").keyword(";sig")).unwrap();
        let shared = Arc::new(Shared::new(config, store));
        let (tx, rx) = channel();
        (Tracker::new(Arc::clone(&shared), tx), shared, rx)
    }

    fn app(hwnd: isize, exe: &str) -> impl FnOnce() -> Foreground {
        let exe = exe.to_owned();
        move || Foreground { hwnd, exe, ..Foreground::default() }
    }

    fn type_into(t: &mut Tracker, hwnd: isize, exe: &str, text: &str) {
        for c in text.chars() {
            if t.begin() && t.enter(hwnd, app(hwnd, exe)) {
                t.feed(Input::Char(c));
            }
        }
    }

    #[test]
    fn a_match_becomes_a_job_for_the_window_in_front() {
        let (mut t, _, jobs) = tracker(ExpanderConfig::default());
        type_into(&mut t, -7, "Editor", "hello ;sig");
        let job = jobs.try_recv().unwrap();
        assert_eq!((job.keyword.as_str(), job.delete_chars, job.hwnd), (";sig", 4, -7));
        assert_eq!(job.restore_delimiter, None);
        assert!(jobs.try_recv().is_err());
    }

    #[test]
    fn another_window_starts_a_new_word() {
        let (mut t, _, jobs) = tracker(ExpanderConfig::default());
        type_into(&mut t, 1, "Editor", ";si");
        type_into(&mut t, 2, "Editor", "g");
        type_into(&mut t, 1, "Editor", "g");
        assert!(jobs.try_recv().is_err());
        type_into(&mut t, 1, "Editor", ";sig");
        assert!(jobs.try_recv().is_ok());
    }

    #[test]
    fn disabled_apps_are_not_tracked() {
        let config = ExpanderConfig { disabled_apps: vec!["Secrets".into()], ..ExpanderConfig::default() };
        let (mut t, shared, jobs) = tracker(config);
        type_into(&mut t, 1, "Secrets", ";sig");
        assert!(jobs.try_recv().is_err());
        assert_eq!(t.matcher.buffered_chars(), 0, "not even remembered");
        // The list takes effect at once, without leaving the app.
        *shared.config.lock().unwrap() = ExpanderConfig { disabled_apps: Vec::new(), ..ExpanderConfig::default() };
        shared.config_generation.fetch_add(1, Ordering::Release);
        type_into(&mut t, 1, "Secrets", ";sig");
        assert!(jobs.try_recv().is_ok());
    }

    /// A process that is no application stands in for an application macOS says nothing about.
    #[test]
    #[cfg(target_os = "macos")]
    fn unknown_apps_are_asked_about_again() {
        let disabled_apps = vec!["com.example.vault".to_owned()];
        let config = ExpanderConfig { disabled_apps: disabled_apps.clone(), ..ExpanderConfig::default() };
        let (mut t, _, jobs) = tracker(config);
        let mut child = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let unknown = Foreground { hwnd: 1, pid: child.id(), exe: "sleep".into(), ..Foreground::default() };
        let known = os::app_listed(&unknown, &disabled_apps);
        let type_there = |t: &mut Tracker, text: &str| {
            for c in text.chars() {
                if t.begin() && t.enter(1, || unknown.clone()) {
                    t.feed(Input::Char(c));
                }
            }
        };
        type_there(&mut t, ";sig;si");
        let (matched, remembered) = (jobs.try_recv().is_ok(), t.matcher.buffered_chars());
        // Now there is an answer, and it counts without leaving the app.
        child.kill().unwrap();
        child.wait().unwrap();
        type_there(&mut t, "g");
        assert!(jobs.try_recv().is_err(), "the word starts now");
        type_there(&mut t, " ;sig");
        assert!(jobs.try_recv().is_ok());
        assert_eq!((known, matched, remembered), (None, false, 0), "nothing was followed before");
    }

    #[test]
    fn switching_off_and_on_forgets_the_word() {
        let (mut t, shared, jobs) = tracker(ExpanderConfig::default());
        type_into(&mut t, 1, "Editor", ";si");
        shared.enabled.store(false, Ordering::Relaxed);
        type_into(&mut t, 1, "Editor", "g;sig");
        shared.enabled.store(true, Ordering::Relaxed);
        type_into(&mut t, 1, "Editor", "g");
        assert!(jobs.try_recv().is_err());
        type_into(&mut t, 1, "Editor", ";sig");
        assert!(jobs.try_recv().is_ok());
    }

    #[test]
    fn new_settings_and_keywords_are_picked_up() {
        let (mut t, shared, jobs) = tracker(ExpanderConfig::default());
        type_into(&mut t, 1, "Editor", ";new");
        shared.store.create(SnippetDraft::new("New", "text").keyword(";new")).unwrap();
        type_into(&mut t, 1, "Editor", " ;new");
        assert_eq!(jobs.try_recv().unwrap().keyword, ";new");
        let config = ExpanderConfig { mode: ExpansionMode::AfterDelimiterDiscard, ..ExpanderConfig::default() };
        *shared.config.lock().unwrap() = config;
        shared.config_generation.fetch_add(1, Ordering::Release);
        type_into(&mut t, 1, "Editor", ";sig");
        assert!(jobs.try_recv().is_err(), "waits for the delimiter now");
        type_into(&mut t, 1, "Editor", " ");
        assert_eq!(jobs.try_recv().unwrap().delete_chars, 5);
    }
}
