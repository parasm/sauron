//! System-wide keyword expansion, like Raycast's snippets or TextExpander.
//!
//! [`Expander::spawn`] starts two threads:
//!
//! * **`sauron-snippets-hook`** installs `WH_KEYBOARD_LL` and `WH_MOUSE_LL` and runs a message
//!   loop. Each key-down is translated with `ToUnicodeEx` using the foreground thread's keyboard
//!   layout (without touching keyboard state, so dead keys keep working) and fed to the pure
//!   [`Matcher`]. Injected events (our own `SendInput`, other tools) are ignored. The callback does
//!   no I/O and never blocks: a match is posted to the worker over a channel and the callback
//!   returns, because Windows silently removes hooks that take longer than a few hundred ms.
//! * **`sauron-snippets-inject`** receives jobs, re-checks the foreground window, renders the
//!   snippet with a fresh [`Context`] from the app's `context_provider`, and types it: Backspace ×
//!   keyword length (plus the delimiter when discarding it), then the text as `KEYEVENTF_UNICODE`
//!   events (short, single-line) or via the clipboard and Ctrl+V (longer or multi-line; the
//!   previous clipboard text is restored after [`ExpanderConfig::clipboard_restore_delay_ms`]),
//!   then the kept delimiter, then Left × characters after `{cursor}`.
//!
//! The word being typed is reset on Enter/Tab/Esc/arrows/Home/End/PgUp/PgDn/Delete/Insert, any
//! Ctrl/Alt/Win chord (AltGr excepted), a foreground-window change and mouse clicks. Backspace pops
//! one character.
//!
//! # Skipped expansions
//!
//! * Snippets whose text contains `{argument}` are never expanded from the keyboard; the app
//!   offers them through its UI where it can ask for the values.
//! * Applications in [`ExpanderConfig::disabled_apps`] (password managers by default) are left
//!   alone: their keystrokes are not even tracked.
//! * When the foreground window belongs to an elevated process and Sauron is not elevated, UIPI
//!   would discard our input, so the expansion is skipped with a log line. (In practice Windows
//!   does not deliver those keystrokes to a non-elevated low-level hook in the first place.)
//! * If the foreground window changed between the match and the injection, nothing is typed.
//!
//! Every outcome is recorded in [`Expander::last_expansion`] for diagnostics; keystrokes and
//! snippet contents are never logged.
//!
//! # Limitations
//!
//! * Characters composed with dead keys are tracked as their base character (the composed character
//!   still appears in the application); keywords containing such characters will not match.
//! * Caps Lock is tracked by observing the key, starting from its state when the hook started; a
//!   toggle made while an elevated window had focus is missed until the key is pressed again.
//! * The Num Lock state is not modelled, so numpad digits may translate wrongly in keywords.
//! * Games using raw input or exclusive-mode keyboards, remote desktop sessions and virtual
//!   machines may not receive injected text, or may receive it out of order.
//! * The clipboard path restores text only; a previous image or file list is left untouched,
//!   meaning the pasted text stays on the clipboard in that case.
//! * `Immediately` mode cannot have one keyword be a prefix of another (`ab` fires before `abc`).

mod matcher;
mod win;

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

pub use matcher::{DEFAULT_DELIMITERS, Delimiter, Expansion, ExpansionMode, Input, Matcher, MatcherConfig};
pub use win::{
    Foreground, InjectOptions, InsertMethod, clipboard_text, current_process_elevated, foreground, set_clipboard_text,
};

use crate::placeholders::{Context, Rendered, Template};
use crate::store::SnippetStore;

/// Applications where expansion is off by default (password managers).
pub const DEFAULT_DISABLED_APPS: [&str; 4] = ["1Password.exe", "KeePass.exe", "KeePassXC.exe", "Bitwarden.exe"];

/// Settings of the [`Expander`]. All fields have defaults, so partial TOML/JSON works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExpanderConfig {
    /// Master switch (the hook stays installed but passes everything through when off).
    pub enabled: bool,
    /// When keywords expand.
    pub mode: ExpansionMode,
    /// Expand keywords typed directly after a letter or digit.
    pub expand_within_words: bool,
    /// Executable names (case-insensitive, `.exe` optional) where expansion is disabled.
    pub disabled_apps: Vec<String>,
    /// Pause between the match and the first injected key (Raycast's "Injection Delay").
    pub injection_delay_ms: u64,
    /// Pause after each batch of injected keys, for slow applications.
    pub key_delay_ms: u64,
    /// Text with at least this many characters (or any line break / tab) is pasted via the clipboard
    /// instead of being typed as Unicode key events.
    pub unicode_limit: usize,
    /// How long after Ctrl+V the previous clipboard text is restored.
    pub clipboard_restore_delay_ms: u64,
}

impl Default for ExpanderConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ExpansionMode::Immediately,
            expand_within_words: false,
            disabled_apps: DEFAULT_DISABLED_APPS.iter().map(|s| (*s).to_owned()).collect(),
            injection_delay_ms: 0,
            key_delay_ms: 5,
            unicode_limit: 200,
            clipboard_restore_delay_ms: 400,
        }
    }
}

impl ExpanderConfig {
    /// The matcher part of the settings.
    pub fn matcher_config(&self) -> MatcherConfig {
        MatcherConfig { mode: self.mode, expand_within_words: self.expand_within_words, ..MatcherConfig::default() }
    }

    /// The injection part of the settings.
    pub fn inject_options(&self) -> InjectOptions {
        InjectOptions {
            key_delay: Duration::from_millis(self.key_delay_ms),
            unicode_limit: self.unicode_limit,
            clipboard_restore_delay: Duration::from_millis(self.clipboard_restore_delay_ms),
        }
    }

    /// True if `exe` (a file name or path, any case, `.exe` optional) is in `disabled_apps`.
    pub fn app_disabled(&self, exe: &str) -> bool {
        let exe = win::normalize_exe(exe);
        !exe.is_empty() && self.disabled_apps.iter().any(|d| win::normalize_exe(d) == exe)
    }
}

/// Why an expansion was not performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The snippet uses `{argument}`; only the UI can ask for values.
    HasArguments,
    /// The keyword no longer belongs to a snippet (deleted or changed meanwhile).
    SnippetMissing,
    /// The foreground application is in [`ExpanderConfig::disabled_apps`].
    DisabledApp,
    /// The foreground window is elevated and Sauron is not (UIPI).
    ElevatedTarget,
    /// The foreground window changed before the text could be inserted.
    ForegroundChanged,
    /// A Win32 call failed (message included).
    Failed(String),
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HasArguments => f.write_str("snippet uses {argument}; expand it from the app instead"),
            Self::SnippetMissing => f.write_str("snippet no longer exists"),
            Self::DisabledApp => f.write_str("expansion is disabled in this application"),
            Self::ElevatedTarget => f.write_str("the target window is elevated (run Sauron as administrator)"),
            Self::ForegroundChanged => f.write_str("the active window changed"),
            Self::Failed(e) => write!(f, "injection failed: {e}"),
        }
    }
}

/// What happened to an expansion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The text was inserted.
    Inserted {
        /// How it was delivered.
        method: InsertMethod,
        /// Characters inserted.
        chars: usize,
        /// Time from the match to the end of injection.
        took: Duration,
    },
    /// Nothing was typed.
    Skipped(SkipReason),
}

/// Diagnostic record of the most recent expansion attempt (no snippet contents).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastExpansion {
    /// When the keyword was matched.
    pub at: SystemTime,
    /// The keyword that matched.
    pub keyword: String,
    /// The snippet, if it still existed.
    pub snippet_id: Option<u64>,
    /// Its name, if it still existed.
    pub snippet_name: Option<String>,
    /// Executable of the foreground window at injection time.
    pub app: String,
    /// Result.
    pub outcome: Outcome,
}

/// Errors from [`Expander::spawn`].
#[derive(Debug)]
pub enum ExpanderError {
    /// `SetWindowsHookExW` refused.
    Hook(windows::core::Error),
    /// A thread could not be created.
    Thread(std::io::Error),
    /// The hook thread ended before reporting.
    HookThreadDied,
}

impl fmt::Display for ExpanderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hook(e) => write!(f, "could not install the keyboard hook: {e}"),
            Self::Thread(e) => write!(f, "could not start a thread: {e}"),
            Self::HookThreadDied => f.write_str("the hook thread ended unexpectedly"),
        }
    }
}

impl std::error::Error for ExpanderError {}

impl From<std::io::Error> for ExpanderError {
    fn from(e: std::io::Error) -> Self {
        Self::Thread(e)
    }
}

/// A matched keyword, handed from the hook thread to the worker.
pub(crate) struct Job {
    pub keyword: String,
    pub delete_chars: usize,
    pub restore_delimiter: Option<Delimiter>,
    /// Foreground window when the keyword was matched.
    pub hwnd: isize,
}

pub(crate) struct Shared {
    pub config: Mutex<ExpanderConfig>,
    pub config_generation: AtomicU64,
    pub enabled: AtomicBool,
    pub store: SnippetStore,
    last: Mutex<Option<LastExpansion>>,
}

/// Handle to the running expander. Dropping it stops the hook.
pub struct Expander {
    shared: Arc<Shared>,
    hook_thread: Option<JoinHandle<()>>,
    hook_thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for Expander {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Expander")
            .field("enabled", &self.is_enabled())
            .field("hook_thread_id", &self.hook_thread_id)
            .field("running", &self.hook_thread.is_some())
            .finish()
    }
}

impl Expander {
    /// Installs the hooks and starts the worker. `context_provider` is called on the worker thread
    /// for every expansion and should return the clipboard history and anything else the app wants
    /// placeholders to see; [`Context::snippet_lookup`] defaults to the store and `{clipboard}` is
    /// read from the real clipboard when the provider leaves the history empty.
    pub fn spawn(
        config: ExpanderConfig,
        store: SnippetStore,
        context_provider: impl Fn() -> Context + Send + 'static,
    ) -> Result<Expander, ExpanderError> {
        let shared = Arc::new(Shared {
            enabled: AtomicBool::new(config.enabled),
            config: Mutex::new(config),
            config_generation: AtomicU64::new(0),
            store,
            last: Mutex::new(None),
        });
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let worker = std::thread::Builder::new().name("sauron-snippets-inject".into()).spawn({
            let shared = Arc::clone(&shared);
            move || worker_loop(&job_rx, &shared, &context_provider)
        })?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let hook_thread = std::thread::Builder::new().name("sauron-snippets-hook".into()).spawn({
            let shared = Arc::clone(&shared);
            move || win::hook_thread_main(shared, job_tx, ready_tx)
        })?;
        match ready_rx.recv() {
            Ok(Ok(hook_thread_id)) => {
                log::info!("snippets: keyword expansion hook installed");
                Ok(Expander { shared, hook_thread: Some(hook_thread), hook_thread_id, worker: Some(worker) })
            }
            Ok(Err(e)) => {
                let _ = hook_thread.join();
                Err(ExpanderError::Hook(e))
            }
            Err(_) => Err(ExpanderError::HookThreadDied),
        }
    }

    /// Replaces the settings; takes effect on the next keystroke.
    pub fn set_config(&self, config: ExpanderConfig) {
        self.shared.enabled.store(config.enabled, Ordering::Relaxed);
        *self.shared.config.lock().unwrap_or_else(|e| e.into_inner()) = config;
        self.shared.config_generation.fetch_add(1, Ordering::Release);
    }

    /// The current settings.
    pub fn config(&self) -> ExpanderConfig {
        self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Turns expansion on or off without unhooking. Re-enabling starts with an empty word.
    pub fn set_enabled(&self, enabled: bool) {
        self.shared.enabled.store(enabled, Ordering::Relaxed);
        self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).enabled = enabled;
    }

    /// Whether expansion is on.
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    /// The most recent expansion attempt, for a diagnostics view.
    pub fn last_expansion(&self) -> Option<LastExpansion> {
        self.shared.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Unhooks and stops both threads (waits up to two seconds each). Also done on drop.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(hook) = self.hook_thread.take() {
            unsafe {
                use windows::Win32::Foundation::{LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
                if let Err(e) = PostThreadMessageW(self.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) {
                    log::warn!("snippets: could not signal the hook thread: {e}");
                }
            }
            join_with_timeout(hook, "hook");
        }
        if let Some(worker) = self.worker.take() {
            join_with_timeout(worker, "inject");
        }
    }
}

impl Drop for Expander {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn join_with_timeout(handle: JoinHandle<()>, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        let _ = handle.join();
    } else {
        log::warn!("snippets: {what} thread did not stop in time; detaching it");
    }
}

fn worker_loop(jobs: &Receiver<Job>, shared: &Shared, provider: &dyn Fn() -> Context) {
    while let Ok(job) = jobs.recv() {
        let record = handle_job(job, shared, provider);
        match &record.outcome {
            Outcome::Inserted { method, chars, took } => log::info!(
                "snippets: expanded snippet {} in {} ({method:?}, {chars} chars, {} ms)",
                record.snippet_id.unwrap_or(0),
                record.app,
                took.as_millis()
            ),
            Outcome::Skipped(reason) => {
                log::info!("snippets: skipped snippet {} in {}: {reason}", record.snippet_id.unwrap_or(0), record.app)
            }
        }
        *shared.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(record);
    }
}

fn handle_job(job: Job, shared: &Shared, provider: &dyn Fn() -> Context) -> LastExpansion {
    let started = Instant::now();
    let at = SystemTime::now();
    let snippet = shared.store.by_keyword(&job.keyword);
    let fg = win::foreground();
    let config = shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let outcome = match &snippet {
        None => Outcome::Skipped(SkipReason::SnippetMissing),
        Some(snippet) => {
            let template = Template::parse(&snippet.text);
            if !template.arguments().is_empty() {
                Outcome::Skipped(SkipReason::HasArguments)
            } else if fg.hwnd != job.hwnd {
                Outcome::Skipped(SkipReason::ForegroundChanged)
            } else if config.app_disabled(&fg.exe) {
                Outcome::Skipped(SkipReason::DisabledApp)
            } else if fg.elevated == Some(true) && !win::current_process_elevated() {
                Outcome::Skipped(SkipReason::ElevatedTarget)
            } else {
                let mut ctx = provider();
                if ctx.snippet_lookup.is_none() {
                    ctx.snippet_lookup = Some(shared.store.snippet_lookup());
                }
                if template.requirements().clipboard_depth > 0
                    && ctx.clipboard.is_empty()
                    && let Some(text) = win::clipboard_text()
                {
                    ctx.clipboard.push(text);
                }
                let rendered = template.render(&ctx);
                if config.injection_delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(config.injection_delay_ms));
                }
                match win::inject(&rendered, job.delete_chars, job.restore_delimiter, &config.inject_options()) {
                    Ok(method) => {
                        shared.store.record_use(snippet.id);
                        Outcome::Inserted { method, chars: rendered.text.chars().count(), took: started.elapsed() }
                    }
                    Err(e) => Outcome::Skipped(SkipReason::Failed(e)),
                }
            }
        }
    };
    LastExpansion {
        at,
        keyword: job.keyword,
        snippet_id: snippet.as_ref().map(|s| s.id),
        snippet_name: snippet.map(|s| s.name),
        app: fg.exe,
        outcome,
    }
}

/// Types `rendered` into the foreground window (for "Paste to active app" from the UI): the text as
/// Unicode key events or via the clipboard, then Left × characters after `{cursor}`.
///
/// Blocking (sleeps for the configured delays): call it from a worker thread, after the launcher
/// window has hidden itself and focus has returned to the target application.
pub fn paste_text(rendered: &Rendered, options: &InjectOptions) -> Result<InsertMethod, String> {
    win::inject(rendered, 0, None, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SnippetDraft;

    #[test]
    fn config_defaults_and_serde() {
        let c = ExpanderConfig::default();
        assert!(c.enabled);
        assert_eq!(c.mode, ExpansionMode::Immediately);
        assert!(!c.expand_within_words);
        assert_eq!(c.disabled_apps, DEFAULT_DISABLED_APPS);
        assert_eq!(c.unicode_limit, 200);
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<ExpanderConfig>(&json).unwrap(), c);
        // Partial documents fill in defaults.
        let partial: ExpanderConfig = serde_json::from_str(r#"{"mode": "after_delimiter_discard"}"#).unwrap();
        assert_eq!(partial.mode, ExpansionMode::AfterDelimiterDiscard);
        assert_eq!(partial.disabled_apps, DEFAULT_DISABLED_APPS);
        let opts = c.inject_options();
        assert_eq!(opts.key_delay, Duration::from_millis(5));
        assert_eq!(c.matcher_config().mode, ExpansionMode::Immediately);
    }

    #[test]
    fn disabled_apps_match_case_insensitively() {
        let c = ExpanderConfig::default();
        assert!(c.app_disabled("1password.exe"));
        assert!(c.app_disabled("KEEPASSXC.EXE"));
        assert!(c.app_disabled("C:\\Program Files\\Bitwarden\\Bitwarden.exe"));
        assert!(!c.app_disabled("notepad.exe"));
        assert!(!c.app_disabled(""));
        let c = ExpanderConfig { disabled_apps: vec!["Code".into()], ..ExpanderConfig::default() };
        assert!(c.app_disabled("code.exe"));
        assert!(!c.app_disabled("1Password.exe"));
    }

    #[test]
    fn skip_reason_display() {
        assert!(SkipReason::HasArguments.to_string().contains("{argument}"));
        assert!(SkipReason::Failed("boom".into()).to_string().contains("boom"));
        assert!(ExpanderError::HookThreadDied.to_string().contains("hook thread"));
    }

    /// Full round trip without any hook: the matcher decides, the worker's decision logic runs.
    #[test]
    fn handle_job_skips_argument_snippets_and_missing_keywords() {
        let store = SnippetStore::in_memory();
        store.create(SnippetDraft::new("Args", "Hi {argument}").keyword(";a")).unwrap();
        let shared = Shared {
            config: Mutex::new(ExpanderConfig::default()),
            config_generation: AtomicU64::new(0),
            enabled: AtomicBool::new(true),
            store: store.clone(),
            last: Mutex::new(None),
        };
        let provider = Context::new;
        let record = handle_job(
            Job { keyword: ";a".into(), delete_chars: 2, restore_delimiter: None, hwnd: 0 },
            &shared,
            &provider,
        );
        assert_eq!(record.outcome, Outcome::Skipped(SkipReason::HasArguments));
        assert_eq!(record.snippet_name.as_deref(), Some("Args"));
        let record = handle_job(
            Job { keyword: ";missing".into(), delete_chars: 8, restore_delimiter: None, hwnd: 0 },
            &shared,
            &provider,
        );
        assert_eq!(record.outcome, Outcome::Skipped(SkipReason::SnippetMissing));
        assert_eq!(record.snippet_id, None);
        // A stale hwnd (no window has handle 0 while a desktop is active) means nothing is typed.
        store.create(SnippetDraft::new("Plain", "text").keyword(";p")).unwrap();
        let record = handle_job(
            Job { keyword: ";p".into(), delete_chars: 2, restore_delimiter: None, hwnd: 0 },
            &shared,
            &provider,
        );
        assert_eq!(record.outcome, Outcome::Skipped(SkipReason::ForegroundChanged));
        assert_eq!(store.get(2).unwrap().use_count, 0, "skipped expansions are not counted as uses");
    }

    // ------------------------------------------------------------------- manual (ignored) tests

    /// Installs the real hook for 20 seconds. Run with
    /// `cargo test --manifest-path crates/snippets/Cargo.toml manual_expander -- --ignored --nocapture`,
    /// then focus Notepad and type `;;sauron` followed by a space.
    #[test]
    #[ignore = "installs a keyboard hook and types into the focused window"]
    fn manual_expander_smoke() {
        let store = SnippetStore::in_memory();
        store
            .create(SnippetDraft::new("Smoke", "Hello from Sauron at {time}! {cursor}<- caret").keyword(";;sauron"))
            .unwrap();
        let config = ExpanderConfig { mode: ExpansionMode::AfterDelimiterKeep, ..ExpanderConfig::default() };
        let expander = Expander::spawn(config, store, Context::new).expect("hook");
        println!("Focus Notepad and type ';;sauron ' within 20 seconds...");
        std::thread::sleep(Duration::from_secs(20));
        println!("last expansion: {:?}", expander.last_expansion());
        expander.stop();
    }

    /// Replaces the clipboard text for a moment and restores it. Run with `-- --ignored`.
    #[test]
    #[ignore = "touches the real clipboard"]
    fn manual_clipboard_roundtrip() {
        let before = clipboard_text();
        set_clipboard_text("sauron-snippets clipboard test", true).unwrap();
        assert_eq!(clipboard_text().as_deref(), Some("sauron-snippets clipboard test"));
        match before {
            Some(t) => set_clipboard_text(&t, true).unwrap(),
            None => println!("clipboard had no text; leaving the test text in place"),
        }
    }

    /// Types into whatever window is focused three seconds after start. Run with `-- --ignored
    /// --nocapture` and focus Notepad.
    #[test]
    #[ignore = "types into the focused window"]
    fn manual_paste_text() {
        println!("Focus a text editor within 3 seconds...");
        std::thread::sleep(Duration::from_secs(3));
        let short = Template::parse("short unicode: héllo 😀 {cursor}|").render(&Context::new());
        paste_text(&short, &InjectOptions::default()).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let long = Template::parse("\nline one\nline two via clipboard {cursor}|").render(&Context::new());
        paste_text(&long, &InjectOptions::default()).unwrap();
    }
}
