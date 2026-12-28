//! Starting a process as the leader of a new session.
//!
//! The standard library only does that by way of `fork` (`pre_exec`; its own `setsid` isn't
//! stable yet). Between `fork` and `exec`, system libraries run code of theirs in a copy of the
//! app that has lost all its other threads, and on macOS that is known to crash now and then in
//! programs that use the network. `posix_spawn` makes the new process in the kernel instead. It
//! is faster too, and passes on nothing but the three standard streams.

use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, c_char, c_int, c_short};
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::ptr;

/// `<sys/spawn.h>`; missing in the `libc` crate.
const POSIX_SPAWN_SETSID: c_int = 0x0400;

/// A process that hasn't been reaped yet. Forgetting it leaves a zombie.
pub(super) struct Child {
    pid: i32,
    /// The reading ends of its output pipes.
    pub(super) output: Option<(OwnedFd, OwnedFd)>,
}

/// Starts the command's program (an absolute path) in a new session, without input and with its
/// output going to pipes. Uses the command's arguments, folder and changes to the environment.
pub(super) fn spawn(command: &Command) -> Result<Child> {
    let program = c_string(command.get_program())?;
    let arguments = std::iter::once(command.get_program()).chain(command.get_args()).map(c_string).collect::<Result<Vec<_>>>()?;
    let environment = environment(command)?;
    let folder = command.get_current_dir().map(|dir| c_string(dir.as_os_str())).transpose()?;

    let (stdout, stdout_writer) = std::io::pipe()?;
    let (stderr, stderr_writer) = std::io::pipe()?;
    let attributes = Attributes::new()?;
    let mut actions = FileActions::new()?;
    // SAFETY: the actions are initialised; the string is copied.
    check(unsafe { libc::posix_spawn_file_actions_addopen(&mut actions.0, 0, c"/dev/null".as_ptr(), libc::O_RDONLY, 0) })?;
    for (writer, target) in [(stdout_writer.as_raw_fd(), 1), (stderr_writer.as_raw_fd(), 2)] {
        // SAFETY: as above; the writers stay open until the process is started.
        check(unsafe { libc::posix_spawn_file_actions_adddup2(&mut actions.0, writer, target) })?;
    }
    if let Some(folder) = &folder {
        // SAFETY: as above; the path is copied.
        check(unsafe { libc::posix_spawn_file_actions_addchdir_np(&mut actions.0, folder.as_ptr()) })?;
    }

    let mut pid = 0;
    // SAFETY: all strings end with NUL and both lists with a null pointer; everything outlives
    // the call, which only reads it (the C signature lacks a `const`).
    check(unsafe {
        libc::posix_spawn(
            &mut pid,
            program.as_ptr(),
            &actions.0,
            &attributes.0,
            pointers(&arguments).as_ptr(),
            pointers(&environment).as_ptr(),
        )
    })?;
    // Our copies of the writing ends are closed here; only the new process keeps the pipes open.
    Ok(Child { pid, output: Some((stdout.into(), stderr.into())) })
}

impl Child {
    pub(super) fn pid(&self) -> i32 {
        self.pid
    }

    /// Reaps the process if it has ended. After that its id is free for others.
    pub(super) fn try_wait(&self) -> Result<Option<ExitStatus>> {
        self.wait_with(libc::WNOHANG)
    }

    /// Blocks until the process has ended, and reaps it.
    pub(super) fn wait(&self) -> Result<Option<ExitStatus>> {
        self.wait_with(0)
    }

    fn wait_with(&self, options: c_int) -> Result<Option<ExitStatus>> {
        loop {
            let mut status = 0;
            // SAFETY: writes the status of this one child.
            match unsafe { libc::waitpid(self.pid, &mut status, options) } {
                0 => return Ok(None),
                -1 => match Error::last_os_error() {
                    e if e.raw_os_error() == Some(libc::EINTR) => {}
                    e => return Err(e),
                },
                _ => return Ok(Some(ExitStatus::from_raw(status))),
            }
        }
    }
}

/// Our own environment with the command's changes, as `NAME=value`.
fn environment(command: &Command) -> Result<Vec<CString>> {
    let mut variables: BTreeMap<_, _> = std::env::vars_os().collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => variables.insert(name.to_owned(), value.to_owned()),
            None => variables.remove(name),
        };
    }
    variables
        .into_iter()
        .map(|(mut name, value)| {
            name.push("=");
            name.push(value);
            c_string(&name)
        })
        .collect()
}

fn c_string(text: &OsStr) -> Result<CString> {
    // Fails for a NUL inside, but `Command` has replaced strings with one already.
    Ok(CString::new(text.as_bytes())?)
}

/// The list `posix_spawn` expects: pointers to the strings, then null.
fn pointers(strings: &[CString]) -> Vec<*mut c_char> {
    strings.iter().map(|s| s.as_ptr().cast_mut()).chain([ptr::null_mut()]).collect()
}

/// These functions return the error instead of setting `errno`.
fn check(status: c_int) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(Error::from_raw_os_error(status)) }
}

struct Attributes(libc::posix_spawnattr_t);

impl Attributes {
    /// A new session, no inherited descriptors, and the signal handling programs expect: nothing
    /// blocked, and `SIGPIPE`, which Rust programs ignore, back to normal.
    fn new() -> Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: initialises `raw`, which `Drop` then owns.
        check(unsafe { libc::posix_spawnattr_init(&mut raw) })?;
        let mut attributes = Self(raw);
        let flags = POSIX_SPAWN_SETSID | libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF;
        // SAFETY: the attributes are initialised; `sigemptyset` initialises the set, which is a
        // plain integer.
        unsafe {
            let mut signals: libc::sigset_t = 0;
            libc::sigemptyset(&mut signals);
            check(libc::posix_spawnattr_setsigmask(&mut attributes.0, &signals))?;
            libc::sigaddset(&mut signals, libc::SIGPIPE);
            check(libc::posix_spawnattr_setsigdefault(&mut attributes.0, &signals))?;
            check(libc::posix_spawnattr_setflags(&mut attributes.0, flags as c_short))?;
        }
        Ok(attributes)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`, destroyed once.
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}

struct FileActions(libc::posix_spawn_file_actions_t);

impl FileActions {
    fn new() -> Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: initialises `raw`, which `Drop` then owns.
        check(unsafe { libc::posix_spawn_file_actions_init(&mut raw) })?;
        Ok(Self(raw))
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`, destroyed once.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Read};

    /// Runs `/bin/sh -c script` with changes to the command and returns its stdout and exit code.
    fn sh(script: &str, change: fn(&mut Command) -> &mut Command) -> (String, Option<i32>) {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script, "sh", "a b", ""]);
        change(&mut command);
        let mut child = spawn(&command).unwrap();
        let (stdout, _stderr) = child.output.take().unwrap();
        let mut text = String::new();
        std::fs::File::from(stdout).read_to_string(&mut text).unwrap();
        (text, child.wait().unwrap().unwrap().code())
    }

    #[test]
    fn passes_arguments_folder_and_environment() {
        assert_eq!(sh("echo \"$1|$2|$#\"; exit 3", |c| c), ("a b||2\n".into(), Some(3)));
        assert_eq!(sh("pwd", |c| c.current_dir("/usr/share")).0, "/usr/share\n");
        let text = sh("echo \"$SAURON_A|${HOME-none}|${PATH:+set}\"", |c| c.env("SAURON_A", "x=y z").env_remove("HOME")).0;
        assert_eq!(text, "x=y z|none|set\n");
    }

    #[test]
    fn starts_from_a_clean_slate() {
        // Kept open by us and not marked close-on-exec; must not show up in the new process.
        // SAFETY: duplicates a descriptor and takes ownership of the copy.
        let leaked = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(libc::dup(2)) };
        let (open, _) = sh(&format!("(: >&{}) 2>/dev/null && echo inherited; echo $$; ps -o pgid= -p $$", leaked.as_raw_fd()), |c| c);
        let lines: Vec<&str> = open.lines().map(str::trim).collect();
        assert_eq!((lines.len(), lines[0]), (2, lines[1]), "{open:?}");
        // Ends quietly with SIGPIPE instead of complaining forever.
        assert_eq!(sh("yes | head -n 1", |c| c), ("y\n".into(), Some(0)));
    }

    #[test]
    fn reports_what_went_wrong() {
        let error = |program: &str, change: fn(&mut Command) -> &mut Command| {
            let mut command = Command::new(program);
            change(&mut command);
            spawn(&command).err().map(|e| e.kind())
        };
        assert_eq!(error("/definitely/not/here", |c| c), Some(ErrorKind::NotFound));
        assert_eq!(error("/etc/hosts", |c| c), Some(ErrorKind::PermissionDenied));
        assert_eq!(error("/bin/echo", |c| c.current_dir("/definitely/not/here")), Some(ErrorKind::NotFound));
        assert_eq!(error("/bin/a\0b", |c| c), Some(ErrorKind::NotFound), "`Command` replaces it with a placeholder");
    }

    #[test]
    fn waiting() {
        let mut command = Command::new("/bin/sleep");
        command.arg("0.3");
        let child = spawn(&command).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        assert!(child.wait().unwrap().unwrap().success());
        assert!(child.try_wait().is_err(), "nothing left to wait for");
    }
}
