//! System-wide keyword expansion, like Raycast's snippets or TextExpander.
//!
//! [`Expander::spawn`] starts two threads:
//!
//! * **`sauron-snippets-hook`** listens to the keyboard. Every key press is turned into the
//!   characters it types and fed to the pure [`Matcher`]. The keystrokes themselves are never held
//!   back or changed. The callback does no I/O and never blocks: a match is posted to the worker
//!   over a channel and the callback returns, because both systems silently remove listeners that
//!   take too long.
//! * **`sauron-snippets-inject`** receives jobs, re-checks the foreground window, renders the
//!   snippet with a fresh [`Context`] from the app's `context_provider`, and types it: Backspace ×
//!   keyword length (plus the delimiter when discarding or re-typing it), then the text as Unicode
//!   key events (short, single-line) or via the clipboard and Ctrl+V / ⌘V (longer or multi-line;
//!   the previous clipboard contents are restored after
//!   [`ExpanderConfig::clipboard_restore_delay_ms`]), then the kept delimiter, then Left ×
//!   characters after `{cursor}`.
//!
//! The word being typed is reset on Enter/Tab/Esc/arrows/Home/End/PgUp/PgDn/Delete/Insert, any
//! Ctrl/Alt/Win chord (AltGr excepted; on macOS ⌃ and ⌘, since ⌥ types characters), a
//! foreground-window change and mouse clicks. Backspace pops one character.
//!
//! # Windows
//!
//! The hook thread installs `WH_KEYBOARD_LL` and `WH_MOUSE_LL` and runs a message loop. Each
//! key-down is translated with `ToUnicodeEx` using the foreground thread's keyboard layout (without
//! touching keyboard state, so dead keys keep working). Injected events (our own `SendInput`, other
//! tools) are ignored. Text is typed as `KEYEVENTF_UNICODE` events.
//!
//! # macOS
//!
//! The hook thread runs a listen-only `CGEventTap` in its own run loop. Listen-only is enough,
//! because even in the after-delimiter modes the delimiter reaches the app first and is deleted
//! together with the keyword, exactly as on Windows. And it is safer: an active tap makes every
//! keystroke on the Mac wait for Sauron.
//!
//! **Permission.** Listening and typing need Accessibility. [`Expander::spawn`] checks and returns
//! `ExpanderError::Permission` when it is missing; it never makes macOS ask. To try again later,
//! call `spawn` once [`permission_granted`] says yes (cheap enough to poll). When the permission is
//! taken away while the expander runs, it goes quiet and resumes by itself when it is given back.
//!
//! **App Nap** is kept away while the hook thread runs; otherwise macOS would slow down an app
//! without a visible window. The Mac itself may still go to sleep.
//!
//! **Password fields.** While any app has secure keyboard entry on, nothing is recorded or expanded.
//!
//! **Sauron's own keystrokes** carry `sauron_mac::keys::EVENT_MARK` and are ignored. Those of other
//! programs (the on-screen keyboard, screen sharing, macro tools) count as typing, because they
//! can't be told apart reliably: a real keystroke that passed another app's event tap looks like
//! that app's.
//!
//! # Skipped expansions
//!
//! * Snippets whose text contains `{argument}` are never expanded from the keyboard; the app
//!   offers them through its UI where it can ask for the values.
//! * Applications in [`ExpanderConfig::disabled_apps`] (password managers by default) are left
//!   alone: their keystrokes are not even tracked.
//! * Windows: when the foreground window belongs to an elevated process and Sauron is not elevated,
//!   UIPI would discard our input, so the expansion is skipped with a log line. (In practice Windows
//!   does not deliver those keystrokes to a non-elevated low-level hook in the first place.)
//! * macOS: when a password field became active meanwhile.
//! * If the foreground window (on macOS: the application) changed between the match and the
//!   injection, nothing is typed. macOS looks again before every step, since the app that copied last
//!   may need seconds to hand over the clipboard that has to be saved before pasting.
//!
//! Every outcome is recorded in [`Expander::last_expansion`] for diagnostics; keystrokes and
//! snippet contents are never logged.
//!
//! # Limitations
//!
//! * `Immediately` mode cannot have one keyword be a prefix of another (`ab` fires before `abc`).
//! * Games using raw input or exclusive-mode keyboards, remote desktop sessions and virtual
//!   machines may not receive injected text, or may receive it out of order.
//! * While an input method (Chinese, Japanese, …) is composing, the keys pressed are tracked, not the
//!   text it makes of them.
//! * An application that rewrites what is typed (autocorrection, smart dashes) before the keyword is
//!   complete changes how much there is to delete, so a character too few or too many may go.
//!
//! Windows only:
//!
//! * Characters composed with dead keys are tracked as their base character (the composed character
//!   still appears in the application); keywords containing such characters will not match.
//! * Caps Lock is tracked by observing the key, starting from its state when the hook started; a
//!   toggle made while an elevated window had focus is missed until the key is pressed again.
//! * The Num Lock state is not modelled, so numpad digits may translate wrongly in keywords.
//! * The clipboard path restores text only; a previous image or file list is left untouched,
//!   meaning the pasted text stays on the clipboard in that case.
//!
//! macOS only:
//!
//! * An app that keeps secure keyboard entry on (Terminal's menu has a switch for it, and some apps
//!   forget to turn it off) stops expansion everywhere until it is off again.
//! * Where macOS doesn't let Sauron read the clipboard (a setting since 15.4), pasted text stays on it.
//!   And a clipboard of more than 64 MB, or one that takes longer than about 1.5 seconds to read, doesn't
//!   come back completely. In both cases only text with line breaks or tabs is pasted; long single-line
//!   text is typed. The same goes for a password on the clipboard, although that would come back.
//! * Universal Clipboard: snippets, and passwords that are put back, stay on this Mac. Anything else
//!   that is put back is on offer to the user's other devices, even if the app that copied it had
//!   restricted it to this Mac.
//! * A character key held down until it repeats ends the word. Most text fields show the accents to
//!   choose from then instead of repeating the character, and nobody outside can tell which it was.

mod delivery;
#[cfg(target_os = "macos")]
mod mac;
mod matcher;
mod tracker;
#[cfg(windows)]
mod win;

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

pub use delivery::{InjectOptions, InsertMethod};
pub use matcher::{DEFAULT_DELIMITERS, Delimiter, Expansion, ExpansionMode, Input, Matcher, MatcherConfig};
pub use os::{clipboard_text, current_process_elevated, foreground, set_clipboard_text};
pub use tracker::Foreground;

use crate::placeholders::{Context, Rendered, Template};
use crate::store::{Snippet, SnippetStore};

/// Applications where expansion is off by default (password managers).
#[cfg(windows)]
pub const DEFAULT_DISABLED_APPS: [&str; 4] = ["1Password.exe", "KeePass.exe", "KeePassXC.exe", "Bitwarden.exe"];
/// Applications where expansion is off by default (password managers).
#[cfg(target_os = "macos")]
pub const DEFAULT_DISABLED_APPS: [&str; 5] = ["1Password", "KeePassXC", "Bitwarden", "Passwords", "Keychain Access"];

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
    /// Executable names (case-insensitive, `.exe` optional) where expansion is disabled. On macOS app
    /// names (`Keychain Access`, `.app` optional) or bundle identifiers.
    pub disabled_apps: Vec<String>,
    /// Pause between the match and the first injected key (Raycast's "Injection Delay").
    pub injection_delay_ms: u64,
    /// Pause after each batch of injected keys, for slow applications.
    pub key_delay_ms: u64,
    /// Text with at least this many characters (or any line break / tab) is pasted via the clipboard
    /// instead of being typed as Unicode key events.
    pub unicode_limit: usize,
    /// How long after Ctrl+V (⌘V) the previous clipboard contents are restored.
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

    /// True if `exe` (a file name or path, any case, `.exe` optional; on macOS an app name, path or
    /// bundle identifier) is in `disabled_apps`.
    pub fn app_disabled(&self, exe: &str) -> bool {
        self.disabled_apps.iter().any(|d| os::same_app(d, exe))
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
    /// The foreground window changed before the text could be inserted, or all of it. The keyword may
    /// have been deleted already.
    ForegroundChanged,
    /// A password field is active (macOS only: secure keyboard entry is on).
    SecureInput,
    /// A system call failed (message included).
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
            Self::SecureInput => f.write_str("a password field is active"),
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
    /// The snippet was not inserted.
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
    /// Executable (on macOS: app name) of the foreground window at injection time.
    pub app: String,
    /// Result.
    pub outcome: Outcome,
}

/// Errors from [`Expander::spawn`].
#[derive(Debug)]
pub enum ExpanderError {
    /// `SetWindowsHookExW` refused.
    #[cfg(windows)]
    Hook(windows::core::Error),
    /// The user hasn't allowed Sauron to listen and type. The pane is where to do that:
    /// [`sauron_mac::permissions::open_settings`] opens it.
    #[cfg(target_os = "macos")]
    Permission(sauron_mac::permissions::Pane),
    /// macOS didn't create the event tap; it doesn't say why.
    #[cfg(target_os = "macos")]
    EventTap,
    /// A thread could not be created.
    Thread(std::io::Error),
    /// The hook thread ended before reporting.
    HookThreadDied,
}

impl ExpanderError {
    /// True when a missing permission is the reason: worth telling the user, and worth another
    /// [`Expander::spawn`] once [`permission_granted`] says yes. Never on Windows.
    pub fn is_permission(&self) -> bool {
        #[cfg(target_os = "macos")]
        return matches!(self, Self::Permission(_));
        #[cfg(windows)]
        return false;
    }
}

/// Whether the system lets this process expand keywords, as far as it says beforehand: on macOS
/// the Accessibility permission, on Windows always. Never prompts, and cheap enough to ask every
/// few seconds while waiting for the user to allow it.
pub fn permission_granted() -> bool {
    os::check_permission().is_ok()
}

impl fmt::Display for ExpanderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(windows)]
            Self::Hook(e) => write!(f, "could not install the keyboard hook: {e}"),
            #[cfg(target_os = "macos")]
            Self::Permission(sauron_mac::permissions::Pane::InputMonitoring) => {
                f.write_str("Allow Sauron under System Settings → Privacy & Security → Input Monitoring")
            }
            #[cfg(target_os = "macos")]
            Self::Permission(_) => sauron_mac::Error::NotTrusted.fmt(f),
            #[cfg(target_os = "macos")]
            Self::EventTap => f.write_str("macOS did not let Sauron listen to the keyboard"),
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
struct Job {
    keyword: String,
    delete_chars: usize,
    restore_delimiter: Option<Delimiter>,
    /// Foreground window when the keyword was matched. On macOS only the application: `-(pid)`.
    hwnd: isize,
}

struct Shared {
    config: Mutex<ExpanderConfig>,
    config_generation: AtomicU64,
    enabled: AtomicBool,
    store: SnippetStore,
    last: Mutex<Option<LastExpansion>>,
}

impl Shared {
    fn new(config: ExpanderConfig, store: SnippetStore) -> Self {
        Self {
            enabled: AtomicBool::new(config.enabled),
            config: Mutex::new(config),
            config_generation: AtomicU64::new(0),
            store,
            last: Mutex::new(None),
        }
    }
}

/// Handle to the running expander. Dropping it stops the hook.
pub struct Expander {
    shared: Arc<Shared>,
    hook_thread: Option<JoinHandle<()>>,
    hook: os::HookHandle,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for Expander {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Expander")
            .field("enabled", &self.is_enabled())
            .field("hook", &self.hook)
            .field("running", &self.hook_thread.is_some())
            .finish()
    }
}

impl Expander {
    /// Installs the hooks and starts the worker. `context_provider` is called on the worker thread
    /// for every expansion and should return the clipboard history and anything else the app wants
    /// placeholders to see; [`Context::snippet_lookup`] defaults to the store and `{clipboard}` is
    /// read from the real clipboard when the provider leaves the history empty.
    ///
    /// On macOS this fails with `ExpanderError::Permission` until the user has allowed it. Nothing
    /// is left running then, so just call it again later; see [`permission_granted`].
    pub fn spawn(
        config: ExpanderConfig,
        store: SnippetStore,
        context_provider: impl Fn() -> Context + Send + 'static,
    ) -> Result<Expander, ExpanderError> {
        os::check_permission()?;
        let shared = Arc::new(Shared::new(config, store));
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let worker = std::thread::Builder::new().name("sauron-snippets-inject".into()).spawn({
            let shared = Arc::clone(&shared);
            move || worker_loop(&job_rx, &shared, &context_provider)
        })?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let hook_thread = std::thread::Builder::new().name("sauron-snippets-hook".into()).spawn({
            let shared = Arc::clone(&shared);
            move || os::hook_thread_main(shared, job_tx, ready_tx)
        })?;
        match ready_rx.recv() {
            Ok(Ok(hook)) => {
                log::info!("snippets: keyword expansion hook installed");
                Ok(Expander { shared, hook_thread: Some(hook_thread), hook, worker: Some(worker) })
            }
            Ok(Err(e)) => {
                let _ = hook_thread.join();
                Err(e)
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
        if let Some(thread) = self.hook_thread.take() {
            self.hook.stop();
            join_with_timeout(thread, "hook");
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
    let fg = foreground();
    let outcome = match &snippet {
        None => Outcome::Skipped(SkipReason::SnippetMissing),
        Some(snippet) => match expand(&job, snippet, &fg, shared, provider) {
            Ok((method, chars)) => {
                shared.store.record_use(snippet.id);
                Outcome::Inserted { method, chars, took: started.elapsed() }
            }
            Err(reason) => Outcome::Skipped(reason),
        },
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

/// Replaces the keyword with the snippet in the window `fg`, unless something speaks against it.
/// Returns how, and the number of characters inserted.
fn expand(
    job: &Job,
    snippet: &Snippet,
    fg: &Foreground,
    shared: &Shared,
    provider: &dyn Fn() -> Context,
) -> Result<(InsertMethod, usize), SkipReason> {
    let config = shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let template = Template::parse(&snippet.text);
    if !template.arguments().is_empty() {
        return Err(SkipReason::HasArguments);
    }
    if !os::is_target(job.hwnd, fg) {
        return Err(SkipReason::ForegroundChanged);
    }
    // Where that isn't known (see `os::app_listed`), better nothing than typing into a password manager.
    if os::app_listed(fg, &config.disabled_apps) != Some(false) {
        return Err(SkipReason::DisabledApp);
    }
    if let Some(reason) = os::obstacle(fg) {
        return Err(reason);
    }
    let mut ctx = provider();
    if ctx.snippet_lookup.is_none() {
        ctx.snippet_lookup = Some(shared.store.snippet_lookup());
    }
    if template.requirements().clipboard_depth > 0
        && ctx.clipboard.is_empty()
        && let Some(text) = clipboard_text()
    {
        ctx.clipboard.push(text);
    }
    let rendered = template.render(&ctx);
    if config.injection_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(config.injection_delay_ms));
    }
    let options = config.inject_options();
    #[cfg(windows)]
    let result = os::inject(&rendered, job.delete_chars, job.restore_delimiter, &options).map_err(SkipReason::Failed);
    // Reading the clipboard, above for the placeholders and again before pasting, can take seconds on
    // macOS, where it may wait for the app that copied. By then the user may be somewhere else, where
    // Backspace would delete and Return would send something. So look again before every step.
    #[cfg(target_os = "macos")]
    let result =
        os::inject(&rendered, job.delete_chars, job.restore_delimiter, &options, &|| os::still_in_front(job.hwnd));
    result.map(|method| (method, rendered.text.chars().count()))
}

/// Types `rendered` into the foreground window (for "Paste to active app" from the UI): the text as
/// Unicode key events or via the clipboard, then Left × characters after `{cursor}`.
///
/// Blocking (sleeps for the configured delays): call it from a worker thread, after the launcher
/// window has hidden itself and focus has returned to the target application.
///
/// On macOS this needs the Accessibility permission; without it the error says where to allow it, and
/// neither the application nor the clipboard is touched. If the user switches to another application
/// before everything is there (saving a large clipboard can take a moment), the rest is not typed; it is
/// an error if that concerns the text.
pub fn paste_text(rendered: &Rendered, options: &InjectOptions) -> Result<InsertMethod, String> {
    #[cfg(windows)]
    return os::inject(rendered, 0, None, options);
    #[cfg(target_os = "macos")]
    return os::paste(rendered, options);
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
    #[cfg(windows)]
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
    #[cfg(target_os = "macos")]
    fn disabled_apps_match_case_insensitively() {
        let c = ExpanderConfig::default();
        for name in ["1password", "KEEPASSXC", "Bitwarden.app", "Keychain Access", "com.bitwarden.desktop.Bitwarden"] {
            assert!(c.app_disabled(name), "{name}");
        }
        assert!(c.app_disabled("/Applications/Bitwarden.app/Contents/MacOS/Bitwarden"));
        assert!(!c.app_disabled("TextEdit"));
        assert!(!c.app_disabled(""));
        // A list from Windows, and identifiers.
        let c = ExpanderConfig {
            disabled_apps: vec!["Code.exe".into(), "com.google.Chrome".into()],
            ..ExpanderConfig::default()
        };
        assert!(c.app_disabled("code") && c.app_disabled("Google Chrome"));
        assert!(!c.app_disabled("1Password"));
    }

    #[test]
    fn skip_reason_display() {
        assert!(SkipReason::HasArguments.to_string().contains("{argument}"));
        assert!(SkipReason::Failed("boom".into()).to_string().contains("boom"));
        assert!(SkipReason::SecureInput.to_string().contains("password"));
        assert!(ExpanderError::HookThreadDied.to_string().contains("hook thread"));
        assert!(!ExpanderError::HookThreadDied.is_permission());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn permission_errors_say_where_to_allow_it() {
        use sauron_mac::permissions::Pane;
        let e = ExpanderError::Permission(Pane::Accessibility);
        assert!(e.is_permission());
        assert_eq!(e.to_string(), "Allow Sauron under System Settings → Privacy & Security → Accessibility");
        let e = ExpanderError::Permission(Pane::InputMonitoring);
        assert!(e.is_permission());
        assert_eq!(e.to_string(), "Allow Sauron under System Settings → Privacy & Security → Input Monitoring");
        assert!(!ExpanderError::EventTap.is_permission());
    }

    /// Only where the permission is missing, as it is for a terminal by default: with it, this would
    /// listen to what the user types.
    #[test]
    #[cfg(target_os = "macos")]
    fn without_permission_nothing_starts() {
        if permission_granted() {
            eprintln!("not tested: this terminal has the Accessibility permission");
            return;
        }
        for _ in 0..2 {
            let e = Expander::spawn(ExpanderConfig::default(), SnippetStore::in_memory(), Context::new).unwrap_err();
            assert!(e.is_permission(), "{e}");
        }
    }

    /// Likewise only without the permission: with it, this would type into the user's app.
    #[test]
    #[cfg(target_os = "macos")]
    fn without_permission_nothing_is_typed() {
        if sauron_mac::permissions::accessibility() {
            eprintln!("not tested: this terminal has the Accessibility permission");
            return;
        }
        let rendered = Rendered { text: "text".into(), cursor: Some(0) };
        let e = paste_text(&rendered, &InjectOptions::default()).unwrap_err();
        assert!(e.contains("Accessibility"), "{e}");
    }

    /// Full round trip without any hook: the matcher decides, the worker's decision logic runs.
    #[test]
    fn handle_job_skips_argument_snippets_and_missing_keywords() {
        let store = SnippetStore::in_memory();
        store.create(SnippetDraft::new("Args", "Hi {argument}").keyword(";a")).unwrap();
        let shared = Shared::new(ExpanderConfig::default(), store.clone());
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
    /// then focus Notepad (TextEdit) and type `;;sauron` followed by a space. On macOS the terminal
    /// needs the Accessibility permission.
    #[test]
    #[ignore = "installs a keyboard hook and types into the focused window"]
    fn manual_expander_smoke() {
        let store = SnippetStore::in_memory();
        store
            .create(SnippetDraft::new("Smoke", "Hello from Sauron at {time}! {cursor}<- caret").keyword(";;sauron"))
            .unwrap();
        let config = ExpanderConfig { mode: ExpansionMode::AfterDelimiterKeep, ..ExpanderConfig::default() };
        let expander = Expander::spawn(config, store, Context::new).expect("hook");
        println!("Focus Notepad or TextEdit and type ';;sauron ' within 20 seconds...");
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
    /// --nocapture` and focus Notepad (TextEdit; the terminal needs the Accessibility permission).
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
