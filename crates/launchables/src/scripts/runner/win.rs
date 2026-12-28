//! Windows: a hidden console, a Job Object around the script, an event to cancel it.

use std::fs::File;
use std::io::{Error, Read, Result};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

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

use super::Ending;

/// A running script in its Job Object.
pub(super) struct Tree {
    child: Child,
    /// `None` when the job could not be set up; then only the interpreter can be killed.
    job: Option<Job>,
}

impl Tree {
    /// Starts the program without input or a console window and puts it in a Job Object.
    pub(super) fn spawn(command: &mut Command, title: &str) -> Result<Self> {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0)
            .spawn()?;
        // Assign to the job while still suspended, so no grandchild can escape it.
        let job = match Job::new().and_then(|job| job.assign(&child).map(|()| job)) {
            Ok(job) => Some(job),
            Err(e) => {
                log::warn!("{title}: no job object for script ({e}); cancel will only kill the interpreter");
                None
            }
        };
        let mut tree = Self { child, job };
        if unsafe { ResumeThread(HANDLE(tree.child.main_thread_handle().as_raw_handle())) } == u32::MAX {
            tree.kill();
            return Err(Error::other("ResumeThread failed"));
        }
        Ok(tree)
    }

    /// The interpreter's process id.
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The pipes for stdout and stderr. Can be taken once.
    pub(super) fn take_output(&mut self) -> Result<(OutputPipe, OutputPipe)> {
        match (self.child.stdout.take(), self.child.stderr.take()) {
            (Some(stdout), Some(stderr)) => Ok((OutputPipe::new(stdout), OutputPipe::new(stderr))),
            _ => Err(Error::other("the script's output is not available")),
        }
    }

    /// Waits until the interpreter ends, `cancel` is set or the time is up.
    pub(super) fn wait(&self, cancel: &CancelSignal, timeout: Option<Duration>) -> Ending {
        let process = HANDLE(self.child.as_raw_handle());
        let timeout_ms = timeout.map_or(INFINITE, |t| t.as_millis().min(u128::from(INFINITE - 1)) as u32);
        match unsafe { WaitForMultipleObjects(&[process, cancel.0.get()], false, timeout_ms) } {
            WAIT_OBJECT_0 => Ending::Exited,
            WAIT_TIMEOUT => Ending::TimedOut,
            wait if wait.0 == WAIT_OBJECT_0.0 + 1 => Ending::Cancelled,
            _ => Ending::Failed,
        }
    }

    /// Ends the interpreter and everything it started.
    pub(super) fn kill(&mut self) {
        match &self.job {
            Some(job) => job.terminate(),
            None => {
                let _ = self.child.kill();
            }
        }
    }

    /// Waits for the interpreter's end, which is certain or imminent, and returns its exit code.
    pub(super) fn exit_code(&mut self) -> Option<i32> {
        self.child.wait().ok().and_then(|status| status.code())
    }

    /// Lets the processes the script left behind on purpose live on.
    pub(super) fn release(&mut self) {
        if let Some(job) = &self.job {
            job.release();
        }
    }
}

/// Ends [`Tree::wait`] when set. Stays set.
pub(super) struct CancelSignal(KernelHandle);

impl CancelSignal {
    pub(super) fn new() -> Result<Self> {
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| Error::other(e.to_string()))?;
        Ok(Self(KernelHandle(event.0 as isize)))
    }

    pub(super) fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0.get());
        }
    }
}

/// The reading end of one of the script's output pipes.
pub(super) struct OutputPipe(File);

impl OutputPipe {
    fn new(pipe: impl Into<OwnedHandle>) -> Self {
        Self(File::from(pipe.into()))
    }

    /// Blocks until there is output; `Ok(0)` is the end.
    pub(super) fn read(&self, buf: &mut [u8]) -> Result<usize> {
        (&self.0).read(buf)
    }

    /// Makes a blocked [`OutputPipe::read`] fail.
    pub(super) fn cancel_read(&self) {
        unsafe {
            let _ = CancelIoEx(HANDLE(self.0.as_raw_handle()), None);
        }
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
