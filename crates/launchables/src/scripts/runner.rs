//! Running a script without blocking: hidden console, Job Object for whole-tree
//! cancellation, capped output capture, timeout.
//!
//! Each run uses three short-lived threads: one reader per output pipe and a waiter
//! that watches the process (and the cancel event / timeout) and assembles the
//! [`RunResult`]. Nothing here blocks the caller.

use std::fs::File;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateEventW, INFINITE, ResumeThread, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

use super::{ScriptCommand, ansi};
use crate::util::{lock, percent_encode};
use crate::win::{decode_output, fresh_path};

/// Per-stream capture cap (1 MB). Output beyond it is read and discarded so the
/// script never blocks on a full pipe; [`RunResult::stdout_truncated`] records it.
pub const OUTPUT_LIMIT: usize = 1024 * 1024;

/// Grace period for the pipe readers after the process has exited; a detached
/// grandchild that inherited the pipes would otherwise keep them open forever.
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
    /// `CreateProcess` failed.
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
    pub exit_code: Option<i32>,
    /// Captured standard output (UTF-8, lossy; OEM code page decoded when needed).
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
/// call [`RunHandle::cancel`] for that.
pub struct RunHandle {
    shared: Arc<Shared>,
}

struct Shared {
    result: Mutex<Option<RunResult>>,
    done: Condvar,
    cancel_requested: AtomicBool,
    cancel_event: Arc<KernelHandle>,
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
    pub fn cancel(&self) {
        if !self.shared.cancel_requested.swap(true, Ordering::SeqCst) {
            unsafe {
                let _ = SetEvent(self.shared.cancel_event.get());
            }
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

/// An owned kernel handle, closed on drop. Handles are process-wide tokens, so
/// moving them between threads is sound.
struct KernelHandle(isize);

unsafe impl Send for KernelHandle {}
unsafe impl Sync for KernelHandle {}

impl KernelHandle {
    fn get(&self) -> HANDLE {
        HANDLE(self.0 as *mut _)
    }
}

impl Drop for KernelHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.get());
        }
    }
}

/// A Job Object with `KILL_ON_JOB_CLOSE`: closing the last handle kills every
/// process still inside it, so a crashing launcher cannot leak script trees either.
struct Job(KernelHandle);

impl Job {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null())?;
            let job = Self(KernelHandle(handle.0 as isize));
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(job)
        }
    }

    fn assign(&self, child: &Child) -> windows::core::Result<()> {
        unsafe { AssignProcessToJobObject(self.0.get(), HANDLE(child.as_raw_handle())) }
    }

    fn terminate(&self) {
        unsafe {
            let _ = TerminateJobObject(self.0.get(), 1);
        }
    }

    /// Clears `KILL_ON_JOB_CLOSE` so processes the script deliberately left running
    /// (`Start-Process notepad`, `start https://…`) survive the handle being closed.
    fn release(&self) {
        unsafe {
            let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            let _ = SetInformationJobObject(
                self.0.get(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
        }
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
/// The interpreter runs with `CREATE_NO_WINDOW` inside a Job Object, in
/// [`ScriptCommand::working_dir`], with stdin closed and a fresh `PATH`.
pub fn run(command: &ScriptCommand, args: &[String], options: RunOptions) -> Result<RunHandle, RunError> {
    let invocation = command.interpreter.invocation(&command.path).map_err(RunError::Interpreter)?;
    let args = marshal_args(command, args)?;

    let mut cmd = Command::new(&invocation.program);
    cmd.args(&invocation.args)
        .arg(&invocation.script)
        .args(&args)
        .current_dir(command.working_dir())
        .env("PATH", fresh_path())
        .env("SAURON_SCRIPT_ID", &command.id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
    for (key, value) in &options.env {
        cmd.env(key, value);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|source| RunError::Spawn { program: invocation.program.clone(), source })?;

    // Assign to the job while still suspended, so no grandchild can escape it.
    let job = match Job::new().and_then(|job| job.assign(&child).map(|()| job)) {
        Ok(job) => Some(job),
        Err(e) => {
            log::warn!("{}: no job object for script ({e}); cancel will only kill the interpreter", command.title);
            None
        }
    };
    unsafe {
        if ResumeThread(HANDLE(child.main_thread_handle().as_raw_handle())) == u32::MAX {
            let _ = child.kill();
            return Err(RunError::Spawn {
                program: invocation.program,
                source: std::io::Error::other("ResumeThread failed"),
            });
        }
    }

    let cancel_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map(|h| KernelHandle(h.0 as isize))
        .map_err(|e| RunError::Spawn { program: invocation.program.clone(), source: std::io::Error::other(e.to_string()) });
    let cancel_event = match cancel_event {
        Ok(h) => Arc::new(h),
        Err(e) => {
            let _ = child.kill();
            return Err(e);
        }
    };

    let shared = Arc::new(Shared {
        result: Mutex::new(None),
        done: Condvar::new(),
        cancel_requested: AtomicBool::new(false),
        cancel_event,
        started,
        pid: child.id(),
    });

    let stdout = child.stdout.take().map(|p| Arc::new(File::from(OwnedHandle::from(p))));
    let stderr = child.stderr.take().map(|p| Arc::new(File::from(OwnedHandle::from(p))));
    let out_reader = stdout.as_ref().map(|f| spawn_reader("sauron-script-stdout", Arc::clone(f)));
    let err_reader = stderr.as_ref().map(|f| spawn_reader("sauron-script-stderr", Arc::clone(f)));

    let waiter_shared = Arc::clone(&shared);
    let title = command.title.clone();
    // Shared with the error path below: if the supervisor thread cannot start, the
    // job is dropped there and KILL_ON_JOB_CLOSE takes the process down.
    let job = Arc::new(Mutex::new(job));
    let waiter_job = Arc::clone(&job);
    let spawned = std::thread::Builder::new().name("sauron-script-wait".into()).spawn(move || {
        let job = lock(&waiter_job).take();
        let result = supervise(child, job, &waiter_shared, options.timeout, (stdout, out_reader), (stderr, err_reader));
        log::debug!(
            "script {title:?} finished: exit={:?} timed_out={} cancelled={} in {:?}",
            result.exit_code,
            result.timed_out,
            result.cancelled,
            result.duration
        );
        *lock(&waiter_shared.result) = Some(result);
        waiter_shared.done.notify_all();
        if let Some(notify) = options.notify {
            notify();
        }
    });
    if let Err(e) = spawned {
        // Could not start the supervisor: make sure nothing is left running.
        if let Some(job) = lock(&job).take() {
            job.terminate();
        }
        return Err(RunError::Spawn { program: invocation.program, source: e });
    }
    Ok(RunHandle { shared })
}

type Capture = Arc<Mutex<(Vec<u8>, bool)>>;
type Pipe = (Option<Arc<File>>, Option<(Capture, JoinHandle<()>)>);

/// Reads a pipe to EOF into a capped buffer (the flag records truncation).
fn spawn_reader(name: &str, file: Arc<File>) -> (Capture, JoinHandle<()>) {
    let capture: Capture = Arc::new(Mutex::new((Vec::new(), false)));
    let sink = Arc::clone(&capture);
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                match (&*file).read(&mut buf) {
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
        })
        .expect("spawn pipe reader thread");
    (capture, thread)
}

/// Waits for exit, cancel or timeout; kills the tree when needed; collects output.
fn supervise(mut child: Child, job: Option<Job>, shared: &Shared, timeout: Duration, stdout: Pipe, stderr: Pipe) -> RunResult {
    let process = HANDLE(child.as_raw_handle());
    let timeout_ms = if timeout.is_zero() { INFINITE } else { timeout.as_millis().min(u128::from(INFINITE - 1)) as u32 };
    let wait = unsafe { WaitForMultipleObjects(&[process, shared.cancel_event.get()], false, timeout_ms) };
    let exited = wait == WAIT_OBJECT_0;
    let cancelled = !exited && shared.cancel_requested.load(Ordering::SeqCst);
    let timed_out = !exited && !cancelled && wait == WAIT_TIMEOUT;
    if !exited {
        match &job {
            Some(job) => job.terminate(),
            None => {
                let _ = child.kill();
            }
        }
    }
    let status = child.wait().ok();
    let duration = shared.started.elapsed();

    let (stdout, stdout_truncated) = collect(stdout);
    let (stderr, stderr_truncated) = collect(stderr);
    if exited && let Some(job) = &job {
        // Normal exit: whatever the script started on purpose may keep running.
        job.release();
    }
    drop(job); // After a kill, KILL_ON_JOB_CLOSE makes sure nothing survives this point.
    RunResult {
        exit_code: if exited { status.and_then(|s| s.code()) } else { None },
        stdout,
        stderr,
        duration,
        timed_out,
        cancelled,
        stdout_truncated,
        stderr_truncated,
    }
}

/// Joins a reader thread, cancelling its blocked read after [`READER_GRACE`].
fn collect((file, reader): Pipe) -> (String, bool) {
    let Some((capture, thread)) = reader else { return (String::new(), false) };
    let deadline = Instant::now() + READER_GRACE;
    while !thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if !thread.is_finished()
        && let Some(file) = &file
    {
        log::debug!("script output pipe still open after exit (detached child?); cancelling read");
        unsafe {
            let _ = CancelIoEx(HANDLE(file.as_raw_handle()), None);
        }
    }
    let _ = thread.join();
    let (bytes, truncated) = std::mem::take(&mut *lock(&capture));
    (decode_output(&bytes), truncated)
}
