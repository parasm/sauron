//! Running a script without blocking: whole-tree cancellation, capped output capture,
//! timeout.
//!
//! Each run uses three short-lived threads: one reader per output pipe and a waiter
//! that watches the process (and the cancel signal / timeout) and assembles the
//! [`RunResult`]. Nothing here blocks the caller.
//!
//! Three things are up to the system, behind the same names in `win.rs` and `mac.rs`:
//!
//! * `Tree`: the running script with everything it starts. Dropping it ends them all,
//!   unless it was released after a normal exit.
//! * `CancelSignal`: ends a `Tree::wait` from another thread.
//! * `OutputPipe`: an output pipe whose blocking read can be ended from another thread.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{ScriptCommand, ansi};
use crate::os::{decode_output, fresh_path, prepare_environment};
use crate::util::{lock, percent_encode};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac::{CancelSignal, OutputPipe, Tree};
#[cfg(windows)]
use win::{CancelSignal, OutputPipe, Tree};

/// Per-stream capture cap (1 MB). Output beyond it is read and discarded so the
/// script never blocks on a full pipe; [`RunResult::stdout_truncated`] records it.
pub const OUTPUT_LIMIT: usize = 1024 * 1024;

/// Grace period for the pipe readers, both together, after the process has exited; a
/// detached grandchild that inherited the pipes would otherwise keep them open forever.
const READER_GRACE: Duration = Duration::from_millis(1500);

/// Called (from a worker thread) when a result becomes available, so a UI can
/// request a repaint instead of polling.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Options for [`run`].
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Kill the whole process tree after this long. `Duration::ZERO` means no timeout.
    pub timeout: Duration,
    /// Extra environment variables for the script (on top of the inherited ones).
    pub env: Vec<(String, String)>,
    /// Optional completion callback.
    pub notify: Option<Notify>,
}

impl RunOptions {
    /// Sixty-second timeout, no extra environment.
    pub fn new() -> Self {
        Self { timeout: Duration::from_secs(60), env: Vec::new(), notify: None }
    }

    /// Sets the timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Adds an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Sets the completion callback.
    pub fn notify(mut self, notify: Notify) -> Self {
        self.notify = Some(notify);
        self
    }
}

impl std::fmt::Debug for RunOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunOptions")
            .field("timeout", &self.timeout)
            .field("env", &self.env)
            .field("notify", &self.notify.is_some())
            .finish()
    }
}

/// Why a script could not be started.
#[derive(Debug)]
pub enum RunError {
    /// No interpreter for the script's type is installed.
    Interpreter(String),
    /// A required argument (0-based index) was empty.
    MissingArgument(usize),
    /// The system could not start the process.
    Spawn {
        /// The interpreter that was launched.
        program: PathBuf,
        /// The OS error.
        source: std::io::Error,
    },
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interpreter(msg) => write!(f, "{msg}"),
            Self::MissingArgument(i) => write!(f, "argument {} is required", i + 1),
            Self::Spawn { program, source } => write!(f, "cannot start {}: {source}", program.display()),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// The outcome of a script run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    /// The interpreter's exit code; `None` when the run was cancelled or timed out.
    /// On macOS a script ended by a signal counts as 128 + signal, as in a shell.
    pub exit_code: Option<i32>,
    /// Captured standard output (UTF-8, lossy; on Windows OEM code page decoded when needed).
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Wall-clock time from start to exit (or kill).
    pub duration: Duration,
    /// The process tree was killed because [`RunOptions::timeout`] elapsed.
    pub timed_out: bool,
    /// The process tree was killed by [`RunHandle::cancel`].
    pub cancelled: bool,
    /// More than [`OUTPUT_LIMIT`] bytes of stdout were produced.
    pub stdout_truncated: bool,
    /// More than [`OUTPUT_LIMIT`] bytes of stderr were produced.
    pub stderr_truncated: bool,
}

impl RunResult {
    /// Exit code 0 and neither cancelled nor timed out.
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && !self.cancelled
    }

    /// First non-empty line of stdout with ANSI sequences removed (inline mode).
    pub fn first_line(&self) -> Option<String> {
        self.first_raw_line().map(|l| ansi::strip(l).trim().to_owned())
    }

    /// Last non-empty line of stdout with ANSI sequences removed (compact/silent modes).
    pub fn last_line(&self) -> Option<String> {
        self.stdout.lines().rev().map(ansi::strip).map(|l| l.trim().to_owned()).find(|l| !l.is_empty())
    }

    /// First non-empty line of stdout *with* ANSI sequences, for [`ansi::parse`].
    pub fn first_raw_line(&self) -> Option<&str> {
        self.stdout.lines().find(|l| !ansi::strip(l).trim().is_empty())
    }

    /// A one-line failure message: the last non-empty stderr line, else stdout's,
    /// else a generic description. `None` on success.
    pub fn error_line(&self) -> Option<String> {
        if self.success() {
            return None;
        }
        if self.timed_out {
            return Some("timed out".to_owned());
        }
        if self.cancelled {
            return Some("cancelled".to_owned());
        }
        let last = |s: &str| s.lines().rev().map(ansi::strip).map(|l| l.trim().to_owned()).find(|l| !l.is_empty());
        last(&self.stderr)
            .or_else(|| last(&self.stdout))
            .or_else(|| Some(format!("exited with code {}", self.exit_code.unwrap_or(-1))))
    }
}

/// A running (or finished) script. Dropping the handle does not stop the script;
/// call [`RunHandle::cancel`] for that. Quitting the app does stop it.
pub struct RunHandle {
    shared: Arc<Shared>,
}

struct Shared {
    result: Mutex<Option<RunResult>>,
    done: Condvar,
    cancel_requested: AtomicBool,
    cancel: CancelSignal,
    started: Instant,
    pid: u32,
}

impl RunHandle {
    /// The result, if the script has finished.
    pub fn try_result(&self) -> Option<RunResult> {
        lock(&self.shared.result).clone()
    }

    /// Waits up to `timeout` for the result. `Duration::ZERO` just polls.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<RunResult> {
        let guard = lock(&self.shared.result);
        if guard.is_some() {
            return guard.clone();
        }
        let (guard, _) = self.shared.done.wait_timeout_while(guard, timeout, |r| r.is_none()).unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }

    /// Blocks until the script finishes (or is cancelled / times out).
    pub fn wait(&self) -> RunResult {
        let guard = lock(&self.shared.result);
        let guard = self.shared.done.wait_while(guard, |r| r.is_none()).unwrap_or_else(|e| e.into_inner());
        guard.clone().unwrap_or_default()
    }

    /// Kills the script and every process it started. Safe to call more than once or
    /// after the script finished. The result arrives shortly after, with `cancelled`.
    /// (On macOS the script gets `SIGTERM` and half a second to clean up first.)
    pub fn cancel(&self) {
        if !self.shared.cancel_requested.swap(true, Ordering::SeqCst) {
            self.shared.cancel.set();
        }
    }

    /// `true` until the result is available.
    pub fn is_running(&self) -> bool {
        lock(&self.shared.result).is_none()
    }

    /// Time since the process was started.
    pub fn elapsed(&self) -> Duration {
        self.shared.started.elapsed()
    }

    /// The interpreter's process id.
    pub fn pid(&self) -> u32 {
        self.shared.pid
    }
}

impl std::fmt::Debug for RunHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunHandle").field("pid", &self.shared.pid).field("running", &self.is_running()).finish()
    }
}

/// Builds the argument list passed after the script path: declared arguments in
/// order (empty when not supplied, percent-encoded when requested), then any extra
/// values verbatim.
pub(crate) fn marshal_args(command: &ScriptCommand, args: &[String]) -> Result<Vec<String>, RunError> {
    let mut out = Vec::with_capacity(args.len().max(command.arguments.len()));
    for (i, spec) in command.arguments.iter().enumerate() {
        let value = args.get(i).map(String::as_str).unwrap_or("");
        if value.is_empty() && !spec.optional {
            return Err(RunError::MissingArgument(i));
        }
        out.push(if spec.percent_encoded { percent_encode(value) } else { value.to_owned() });
    }
    out.extend(args.iter().skip(command.arguments.len()).cloned());
    // Trailing empty (optional) arguments are dropped; the script sees them as unset
    // either way, and `cmd.exe` cannot receive an empty argument at all.
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    Ok(out)
}

/// Starts `command` with `args` (one value per declared argument) and returns at once.
///
/// The interpreter runs in the background in [`ScriptCommand::working_dir`], with stdin
/// closed and a fresh `PATH`: on Windows with `CREATE_NO_WINDOW` inside a Job Object, on
/// macOS in a session (and process group) of its own.
pub fn run(command: &ScriptCommand, args: &[String], options: RunOptions) -> Result<RunHandle, RunError> {
    let invocation = command.interpreter.invocation(&command.path).map_err(RunError::Interpreter)?;
    let args = marshal_args(command, args)?;
    if args.iter().any(|arg| arg.contains('\0')) {
        let source = std::io::Error::new(std::io::ErrorKind::InvalidInput, "an argument contains a NUL character");
        return Err(RunError::Spawn { program: invocation.program, source });
    }

    let mut cmd = Command::new(&invocation.program);
    cmd.args(&invocation.args)
        .arg(&invocation.script)
        .args(&args)
        .current_dir(command.working_dir())
        .env("PATH", fresh_path())
        .env("SAURON_SCRIPT_ID", &command.id);
    prepare_environment(&mut cmd);
    for (key, value) in &options.env {
        cmd.env(key, value);
    }
    start(cmd, &command.title, options.timeout, options.notify)
        .map_err(|source| RunError::Spawn { program: invocation.program, source })
}

/// Starts any program (given with its absolute path) the way [`run`] starts scripts: no input,
/// output captured. `title` is for the log.
pub(crate) fn start(mut cmd: Command, title: &str, timeout: Duration, notify: Option<Notify>) -> std::io::Result<RunHandle> {
    let cancel = CancelSignal::new()?;
    let started = Instant::now();
    // From here on, an early return drops the tree, which ends whatever was started.
    let mut tree = Tree::spawn(&mut cmd, title)?;
    let shared = Arc::new(Shared {
        result: Mutex::new(None),
        done: Condvar::new(),
        cancel_requested: AtomicBool::new(false),
        cancel,
        started,
        pid: tree.pid(),
    });
    let (stdout, stderr) = tree.take_output()?;
    let stdout = Reader::spawn("sauron-script-stdout", stdout)?;
    let stderr = Reader::spawn("sauron-script-stderr", stderr)?;

    let waiter_shared = Arc::clone(&shared);
    let title = title.to_owned();
    std::thread::Builder::new().name("sauron-script-wait".into()).spawn(move || {
        let result = supervise(tree, &waiter_shared, timeout, stdout, stderr);
        log::debug!(
            "script {title:?} finished: exit={:?} timed_out={} cancelled={} in {:?}",
            result.exit_code,
            result.timed_out,
            result.cancelled,
            result.duration
        );
        *lock(&waiter_shared.result) = Some(result);
        waiter_shared.done.notify_all();
        if let Some(notify) = notify {
            notify();
        }
    })?;
    Ok(RunHandle { shared })
}

/// Why `Tree::wait` came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    /// The interpreter ended by itself.
    Exited,
    /// The [`CancelSignal`] was set.
    Cancelled,
    /// The time was up.
    TimedOut,
    /// Waiting didn't work; the script is ended to be safe.
    Failed,
}

/// Collects what a script writes to one of its output pipes.
struct Reader {
    pipe: Arc<OutputPipe>,
    /// The first [`OUTPUT_LIMIT`] bytes, and whether there were more.
    capture: Arc<Mutex<(Vec<u8>, bool)>>,
    thread: JoinHandle<()>,
}

impl Reader {
    /// Reads the pipe to its end on a thread of its own.
    fn spawn(name: &str, pipe: OutputPipe) -> std::io::Result<Self> {
        let pipe = Arc::new(pipe);
        let capture = Arc::new(Mutex::new((Vec::new(), false)));
        let (source, sink) = (Arc::clone(&pipe), Arc::clone(&capture));
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                match source.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = lock(&sink);
                        let room = OUTPUT_LIMIT.saturating_sub(guard.0.len());
                        if n > room {
                            guard.1 = true;
                        }
                        guard.0.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
            }
        })?;
        Ok(Self { pipe, capture, thread })
    }

    /// The captured text and whether it was cut. Waits for the end of the output, but not
    /// beyond `deadline`.
    fn collect(self, deadline: Instant) -> (String, bool) {
        while !self.thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !self.thread.is_finished() {
            log::debug!("script output pipe still open after exit (detached child?); cancelling read");
            self.pipe.cancel_read();
        }
        let _ = self.thread.join();
        let (bytes, truncated) = std::mem::take(&mut *lock(&self.capture));
        (decode_output(&bytes), truncated)
    }
}

/// Waits for exit, cancel or timeout; kills the tree when needed; collects output.
fn supervise(mut tree: Tree, shared: &Shared, timeout: Duration, stdout: Reader, stderr: Reader) -> RunResult {
    let ending = tree.wait(&shared.cancel, (!timeout.is_zero()).then_some(timeout));
    let exited = ending == Ending::Exited;
    let cancelled = !exited && shared.cancel_requested.load(Ordering::SeqCst);
    let timed_out = !cancelled && ending == Ending::TimedOut;
    if !exited {
        tree.kill();
    }
    let exit_code = tree.exit_code();
    let duration = shared.started.elapsed();

    // One deadline: whoever keeps one pipe open usually has the other one too.
    let deadline = Instant::now() + READER_GRACE;
    let (stdout, stdout_truncated) = stdout.collect(deadline);
    let (stderr, stderr_truncated) = stderr.collect(deadline);
    if exited {
        // Normal exit: whatever the script started on purpose may keep running.
        tree.release();
    }
    drop(tree); // After a kill, this makes sure nothing survives this point.
    RunResult {
        exit_code: if exited { exit_code } else { None },
        stdout,
        stderr,
        duration,
        timed_out,
        cancelled,
        stdout_truncated,
        stderr_truncated,
    }
}
