//! Raycast-compatible Script Commands.
//!
//! A script command is any script file whose first 60 lines carry metadata comments such
//! as `# @raycast.title Say Hello` (`@sauron.<key>` works too and wins over
//! `@raycast.<key>`):
//!
//! ```text
//! # Required parameters:
//! # @raycast.schemaVersion 1
//! # @raycast.title Say Hello
//! # @raycast.mode compact
//! # Optional parameters:
//! # @raycast.icon 👋
//! # @raycast.argument1 { "type": "text", "placeholder": "Name" }
//! ```
//!
//! Which files count as scripts depends on the system (see [`Interpreter`]):
//!
//! * Windows: `.ps1`, `.bat`, `.cmd`, `.py`, `.js` and `.sh`.
//! * macOS: `.sh`, `.py`, `.js`, `.rb`, `.swift`, `.applescript` (and `.scpt` as text),
//!   executables without extension that start with `#!`, and `.ps1` if `pwsh` is installed.
//!
//! What to call:
//!
//! * [`discover`] scans folders and parses metadata (call it on a worker thread).
//! * [`run`] starts a script without blocking and returns a [`RunHandle`].
//! * [`InlineRefresher`] keeps the first output line of `inline` scripts fresh.
//! * [`ansi`] turns coloured output into styled spans.

mod interpreter;
mod metadata;
mod refresher;
mod runner;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use crate::ansi;
pub use interpreter::Interpreter;
pub use metadata::{ParseOutcome, parse_argument, parse_refresh_time, parse_script};
pub use refresher::{InlineOutput, InlineRefresher, RefresherOptions};
pub use runner::{Notify, OUTPUT_LIMIT, RunError, RunHandle, RunOptions, RunResult, run};
#[cfg(target_os = "macos")]
pub(crate) use runner::start;

/// Only the first this-many lines of a script are searched for metadata.
pub const METADATA_LINES: usize = 60;

/// Shortest allowed `refreshTime` for inline scripts.
pub const MIN_REFRESH_TIME: Duration = Duration::from_secs(10);

/// How a script's output is presented (`@raycast.mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputMode {
    /// Show the whole output in a terminal-like view (ANSI colours allowed).
    FullOutput,
    /// Show the last output line in a toast.
    Compact,
    /// Close the window and show the last output line in a HUD.
    Silent,
    /// Show the first output line inside the root search item, refreshed every
    /// `refreshTime`. Without `refreshTime` it behaves like [`OutputMode::Compact`].
    Inline,
}

impl OutputMode {
    /// Parses a metadata value (case-insensitive): `fullOutput`, `compact`, `silent`, `inline`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fulloutput" => Some(Self::FullOutput),
            "compact" => Some(Self::Compact),
            "silent" => Some(Self::Silent),
            "inline" => Some(Self::Inline),
            _ => None,
        }
    }

    /// The Raycast spelling of the mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullOutput => "fullOutput",
            Self::Compact => "compact",
            Self::Silent => "silent",
            Self::Inline => "inline",
        }
    }
}

/// `@raycast.icon` / `@raycast.iconDark`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScriptIcon {
    /// An emoji (or any short text) to draw as the icon.
    Emoji(String),
    /// An image file, resolved to an absolute path (relative paths are relative to
    /// the script's folder). Not checked for existence.
    File(PathBuf),
    /// An `http(s)://` image URL. Fetching it is up to the UI.
    Url(String),
}

/// The kind of input field for an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArgumentKind {
    /// Free text.
    Text,
    /// Masked text.
    Password,
    /// A choice from [`ScriptArgument::data`].
    Dropdown,
}

/// One dropdown choice: `title` is shown, `value` is passed to the script.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DropdownOption {
    /// Label shown to the user.
    pub title: String,
    /// Value passed to the script.
    pub value: String,
}

/// `@raycast.argument1..3`, passed to the script as positional arguments `$1..$3`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScriptArgument {
    /// Field type.
    pub kind: ArgumentKind,
    /// Placeholder text for the input field (may be empty).
    pub placeholder: String,
    /// Optional arguments may be left empty; an empty string is still passed so
    /// later arguments keep their positions.
    pub optional: bool,
    /// Percent-encode the value (like `encodeURIComponent`) before passing it.
    pub percent_encoded: bool,
    /// Choices for [`ArgumentKind::Dropdown`] (empty otherwise).
    pub data: Vec<DropdownOption>,
}

/// A parsed script command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCommand {
    /// Stable id derived from the script's absolute path (`script:<16 hex digits>`).
    pub id: String,
    /// Absolute path of the script file.
    pub path: PathBuf,
    /// `@raycast.title`.
    pub title: String,
    /// `@raycast.mode`.
    pub mode: OutputMode,
    /// `@raycast.packageName` (UIs often fall back to the folder name).
    pub package_name: Option<String>,
    /// `@raycast.icon`.
    pub icon: Option<ScriptIcon>,
    /// `@raycast.iconDark`, for dark themes.
    pub icon_dark: Option<ScriptIcon>,
    /// `@raycast.description`.
    pub description: Option<String>,
    /// `@raycast.author`.
    pub author: Option<String>,
    /// `@raycast.authorURL`.
    pub author_url: Option<String>,
    /// Up to three arguments, in order.
    pub arguments: Vec<ScriptArgument>,
    /// `@raycast.needsConfirmation`: ask before running.
    pub needs_confirmation: bool,
    /// `@raycast.refreshTime` (inline mode only, at least [`MIN_REFRESH_TIME`]).
    pub refresh_time: Option<Duration>,
    /// `@raycast.currentDirectoryPath`, expanded (`~`, `%VAR%`, `$VAR`) and absolute.
    pub current_dir: Option<PathBuf>,
    /// Which interpreter runs the file (from its extension; a `#!` line has its say when
    /// the script is run).
    pub interpreter: Interpreter,
}

impl ScriptCommand {
    /// The directory the script runs in: `current_dir` when it exists, otherwise the
    /// script's own folder.
    pub fn working_dir(&self) -> PathBuf {
        match &self.current_dir {
            Some(dir) if dir.is_dir() => dir.clone(),
            other => {
                if let Some(dir) = other {
                    log::warn!("{}: currentDirectoryPath {} does not exist; using the script's folder", self.title, dir.display());
                }
                self.path.parent().map(Path::to_path_buf).unwrap_or_default()
            }
        }
    }

    /// `true` for inline scripts with a `refreshTime`, which run automatically.
    pub fn auto_refreshes(&self) -> bool {
        self.mode == OutputMode::Inline && self.refresh_time.is_some()
    }

    /// The mode the UI should use after a manual run: inline scripts without a
    /// `refreshTime` behave like `compact` (as in Raycast).
    pub fn effective_mode(&self) -> OutputMode {
        if self.mode == OutputMode::Inline && self.refresh_time.is_none() { OutputMode::Compact } else { self.mode }
    }

    /// Whether any argument must be filled in before running.
    pub fn has_required_arguments(&self) -> bool {
        self.arguments.iter().any(|a| !a.optional)
    }
}

/// Result of [`discover`].
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    /// Valid commands, sorted by title (then path).
    pub commands: Vec<ScriptCommand>,
    /// Problems worth showing in a diagnostics view: unreadable folders or files,
    /// scripts skipped for missing/invalid metadata, and scripts loaded with fixes.
    pub warnings: Vec<(PathBuf, String)>,
}

/// Stable id for a script path: FNV-1a of the lower-cased absolute path. (Mac disks ignore
/// case too, unless they were formatted not to.)
pub fn script_id(path: &Path) -> String {
    let path = path.to_string_lossy();
    let normalized = if cfg!(windows) { path.replace('/', "\\").to_lowercase() } else { path.to_lowercase() };
    format!("script:{:016x}", crate::util::fnv1a64(normalized.as_bytes()))
}

/// Scans each folder (and one level of subfolders) for script commands.
///
/// Files without any `@raycast.`/`@sauron.` metadata are ignored silently, as are
/// hidden files, `*.template.*` files (Raycast's convention for scripts that must be
/// edited first), scripts whose `platform` excludes this system, and kinds of scripts that
/// don't run on it (`.bat` on macOS, `.ps1` on a Mac without `pwsh`).
///
/// Blocking: call it from a worker thread. Apart from the file I/O, the first call on macOS
/// that finds something waits for the user's login shell to tell its `PATH`, so that [`run`]
/// finds the user's tools. That is usually a fraction of a second, up to 2 seconds when a
/// start-up file leaves something running in the background. A shell that hangs is ended
/// after 5 seconds, which can take 2 more.
pub fn discover(dirs: &[PathBuf]) -> Discovery {
    let mut discovery = Discovery::default();
    let mut seen = HashSet::new();
    for dir in dirs {
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.clone());
        let (files, subdirs) = match list_dir(&dir) {
            Ok(listing) => listing,
            Err(e) => {
                discovery.warnings.push((dir.clone(), format!("cannot read folder: {e}")));
                continue;
            }
        };
        for file in files {
            consider(&file, &mut discovery, &mut seen);
        }
        for sub in subdirs {
            match list_dir(&sub) {
                Ok((files, _)) => files.iter().for_each(|f| consider(f, &mut discovery, &mut seen)),
                Err(e) => discovery.warnings.push((sub.clone(), format!("cannot read folder: {e}"))),
            }
        }
    }
    if !discovery.commands.is_empty() {
        crate::os::settle_path();
    }
    discovery.commands.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then_with(|| a.path.cmp(&b.path)));
    discovery
}

/// Lists candidate script files and visible subfolders, sorted by name.
fn list_dir(dir: &Path) -> std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Some(meta) = crate::os::visible_metadata(&entry) else { continue };
        let path = entry.path();
        if meta.is_dir() {
            if name != "node_modules" && name != "__pycache__" {
                dirs.push(path);
            }
        } else if is_candidate(&path, &meta) && !name.to_lowercase().contains(".template.") {
            files.push(path);
        }
    }
    files.sort();
    dirs.sort();
    Ok((files, dirs))
}

/// Whether the file could be a script, going by its name.
#[cfg(windows)]
fn is_candidate(path: &Path, _meta: &std::fs::Metadata) -> bool {
    Interpreter::for_path(path).is_some()
}

/// Whether the file could be a script, going by its name and permissions: without an
/// extension it has to be executable.
#[cfg(target_os = "macos")]
fn is_candidate(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match path.extension() {
        Some(_) => Interpreter::for_path(path).is_some(),
        None => meta.permissions().mode() & 0o111 != 0,
    }
}

fn consider(path: &Path, discovery: &mut Discovery, seen: &mut HashSet<String>) {
    if !seen.insert(script_id(path)) {
        return;
    }
    let source = match read_head(path) {
        Ok(source) => source,
        Err(e) => {
            discovery.warnings.push((path.to_path_buf(), format!("cannot read file: {e}")));
            return;
        }
    };
    let outcome = parse_script(path, &source);
    if outcome != ParseOutcome::NotAScriptCommand && !Interpreter::for_script(path, &source).is_none_or(Interpreter::runs_here) {
        log::debug!("{}: this kind of script doesn't run on this system", path.display());
        return;
    }
    match outcome {
        ParseOutcome::Command { command, warnings } => {
            discovery.warnings.extend(warnings.into_iter().map(|w| (path.to_path_buf(), w)));
            discovery.commands.push(*command);
        }
        ParseOutcome::Invalid(reason) => discovery.warnings.push((path.to_path_buf(), format!("skipped: {reason}"))),
        ParseOutcome::Excluded(reason) => log::debug!("{}: {reason}", path.display()),
        ParseOutcome::NotAScriptCommand => {}
    }
}

/// Reads enough of the file to cover [`METADATA_LINES`] lines.
fn read_head(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(64 * 1024).read_to_end(&mut bytes)?;
    Ok(crate::util::decode_text(&bytes))
}

#[cfg(test)]
mod tests;
