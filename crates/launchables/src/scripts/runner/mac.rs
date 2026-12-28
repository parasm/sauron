//! macOS: a session of its own for the script, a kernel queue to wait for it.
//!
//! macOS has no Job Objects. A script is therefore started as the leader of a new session, which
//! everything it starts belongs to: also background jobs that a shell puts in process groups of
//! their own, and processes whose parent has ended. Only a program that starts another session
//! (a daemon) gets out; it is found through its parents as long as those are running.
//!
//! Without a terminal behind the session, programs that want to ask something on `/dev/tty`
//! (`sudo`, `ssh`) fail at once instead of waiting for an answer nobody can give.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant, SystemTime};

use sauron_mac::process;

mod spawn;

use self::spawn::Child;
use super::Ending;
use crate::util::lock;

/// How long a script may clean up after `SIGTERM` before `SIGKILL` ends it.
const TERM_GRACE: Duration = Duration::from_millis(500);

/// How long to wait for the remains of a killed process. Normally they are there at once.
const REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// The scripts to end when Sauron quits, by the id of their session. An entry goes before its
/// process is reaped, so the ids in here can't have been given to anybody else.
static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// A running script and everything it started.
pub(super) struct Tree {
    /// `None` when the interpreter has ended and been reaped. Until then its process id, which is
    /// the id of the process group and the session too, stays reserved.
    child: Option<Child>,
    leader: i32,
}

impl Tree {
    /// Starts the program as the leader of a new session, without input.
    pub(super) fn spawn(command: &mut Command, _title: &str) -> Result<Self> {
        let child = spawn::spawn(command)?;
        let leader = child.pid();
        end_at_exit(leader);
        Ok(Self { child: Some(child), leader })
    }

    /// The interpreter's process id.
    pub(super) fn pid(&self) -> u32 {
        self.leader.cast_unsigned()
    }

    /// The pipes for stdout and stderr. Can be taken once.
    pub(super) fn take_output(&mut self) -> Result<(OutputPipe, OutputPipe)> {
        let pipes = self.child.as_mut().and_then(|child| child.output.take());
        let (stdout, stderr) = pipes.ok_or_else(|| Error::other("the script's output is not available"))?;
        Ok((OutputPipe::new(stdout)?, OutputPipe::new(stderr)?))
    }

    /// Waits until the interpreter ends, `cancel` is set or the time is up. Doesn't reap.
    pub(super) fn wait(&self, cancel: &CancelSignal, timeout: Option<Duration>) -> Ending {
        let woken = match cancel.0.add(self.leader as usize, libc::EVFILT_PROC, libc::NOTE_EXIT) {
            Ok(()) => cancel.0.wait(timeout),
            // Ended before we asked.
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return Ending::Exited,
            Err(e) => Err(e),
        };
        match woken {
            Ok(Woken { by_event: true, .. }) => Ending::Exited,
            Ok(Woken { by_signal: true, .. }) => Ending::Cancelled,
            Ok(_) => Ending::TimedOut,
            Err(e) => {
                log::warn!("cannot wait for process {}: {e}", self.leader);
                Ending::Failed
            }
        }
    }

    /// Ends the interpreter and everything it started: politely first, so that scripts can remove
    /// their temporary files (`trap … TERM`), then by force.
    pub(super) fn kill(&mut self) {
        if self.child.is_none() {
            return;
        }
        let mut members = members(self.leader, &HashSet::new());
        self.signal(&members, libc::SIGTERM);
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline && !members.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            members = self::members(self.leader, &members);
        }
        self.kill_now(members);
    }

    /// Repeats until nothing is left, because the processes may be starting others meanwhile.
    fn kill_now(&self, mut members: HashSet<Member>) {
        for _ in 0..20 {
            self.signal(&members, libc::SIGKILL);
            std::thread::sleep(Duration::from_millis(5));
            members = self::members(self.leader, &members);
            if members.is_empty() {
                return;
            }
        }
        // Processes of other users (`sudo`) or stuck in the kernel.
        log::warn!("could not end these processes of a script: {:?}", members.iter().map(|m| m.pid).collect::<Vec<_>>());
    }

    /// Signals the group in one go, then the members outside of it.
    fn signal(&self, members: &HashSet<Member>, signal: i32) {
        // SAFETY: plain system calls. The group is the script's: its leader has not been reaped.
        unsafe { libc::killpg(self.leader, signal) };
        for member in members {
            // SAFETY: as above.
            if unsafe { libc::getpgid(member.pid) } != self.leader {
                let _ = if signal == libc::SIGKILL { process::kill(member.pid) } else { process::terminate(member.pid) };
            }
        }
    }

    /// Reaps the interpreter, which has ended or been killed, and returns its exit code; 128 +
    /// signal when a signal ended it. Waits a moment at most.
    pub(super) fn exit_code(&mut self) -> Option<i32> {
        let child = self.child.take()?;
        lock(&RUNNING).retain(|&leader| leader != self.leader);
        let deadline = Instant::now() + REAP_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return shell_code(status),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
                Ok(None) => break,
                Err(e) => {
                    log::warn!("cannot get the exit code of process {}: {e}", self.leader);
                    return None;
                }
            }
        }
        // It couldn't be killed. Leave it to a thread, so that it doesn't end up as a zombie.
        let _ = std::thread::Builder::new().name("sauron-script-reap".into()).spawn(move || child.wait());
        None
    }

    /// Lets the processes the script left behind on purpose live on. Nothing to do: once the
    /// interpreter is reaped, nobody touches them any more.
    pub(super) fn release(&mut self) {}
}

impl Drop for Tree {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.kill_now(members(self.leader, &HashSet::new()));
            self.exit_code();
        }
    }
}

fn shell_code(status: ExitStatus) -> Option<i32> {
    status.code().or_else(|| status.signal().map(|signal| 128 + signal))
}

/// A process of a script. With the time it started, because process ids are used again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Member {
    pid: i32,
    started: Option<SystemTime>,
}

/// The running processes that belong to the script: those in its session, those of `known` that
/// are still there, and all descendants of either.
fn members(leader: i32, known: &HashSet<Member>) -> HashSet<Member> {
    let own_pid = std::process::id().cast_signed();
    let mut candidates: Vec<(i32, Member)> = process::list()
        .into_iter()
        .filter(|p| p.pid > 1 && p.pid != own_pid)
        .map(|p| (p.ppid, Member { pid: p.pid, started: p.started }))
        .collect();
    let mut found = HashSet::new();
    let mut pids = HashSet::from([leader]);
    loop {
        // Repeated, because children can come before their parents in the list.
        let before = found.len();
        candidates.retain(|(parent, member)| {
            // SAFETY: plain system call.
            let belongs = pids.contains(parent) || known.contains(member) || unsafe { libc::getsid(member.pid) } == leader;
            if belongs {
                pids.insert(member.pid);
                found.insert(member.clone());
            }
            !belongs
        });
        if found.len() == before {
            return found;
        }
    }
}

/// Makes sure the script ends when Sauron quits, as the Job Object does it on Windows. (Unlike
/// there, a script survives if Sauron crashes; it then runs to its end.)
fn end_at_exit(leader: i32) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // SAFETY: the function lives as long as the program and doesn't unwind.
        if unsafe { libc::atexit(end_running) } != 0 {
            log::warn!("scripts will not be ended when Sauron quits");
        }
    });
    lock(&RUNNING).push(leader);
}

extern "C" fn end_running() {
    // Kept locked: nothing may be reaped until we are done, or an id could change hands.
    let running = lock(&RUNNING);
    for &leader in running.iter() {
        for member in members(leader, &HashSet::new()) {
            let _ = process::kill(member.pid);
        }
    }
}

/// Ends [`Tree::wait`] when set. Stays set.
pub(super) struct CancelSignal(EventQueue);

impl CancelSignal {
    pub(super) fn new() -> Result<Self> {
        EventQueue::new().map(Self)
    }

    pub(super) fn set(&self) {
        self.0.signal();
    }
}

/// The reading end of one of the script's output pipes.
pub(super) struct OutputPipe {
    file: File,
    events: EventQueue,
}

impl OutputPipe {
    fn new(pipe: OwnedFd) -> Result<Self> {
        let events = EventQueue::new()?;
        events.add(pipe.as_raw_fd() as usize, libc::EVFILT_READ, 0)?;
        Ok(Self { file: File::from(pipe), events })
    }

    /// Blocks until there is output; `Ok(0)` is the end.
    pub(super) fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if self.events.wait(None)?.by_signal { Ok(0) } else { (&self.file).read(buf) }
    }

    /// Ends a blocked [`OutputPipe::read`].
    pub(super) fn cancel_read(&self) {
        self.events.signal();
    }
}

/// A kernel event queue (`kqueue`) with one event built in that any thread can signal.
struct EventQueue(OwnedFd);

/// What ended [`EventQueue::wait`]; neither when the time was up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Woken {
    /// [`EventQueue::signal`] was called, now or earlier.
    by_signal: bool,
    /// Something added with [`EventQueue::add`] happened.
    by_event: bool,
}

impl EventQueue {
    const SIGNAL: usize = 1;

    fn new() -> Result<Self> {
        // SAFETY: `kqueue` returns a new descriptor that nobody else owns, or -1.
        let queue = unsafe {
            match libc::kqueue() {
                -1 => return Err(Error::last_os_error()),
                fd => Self(OwnedFd::from_raw_fd(fd)),
            }
        };
        queue.add(Self::SIGNAL, libc::EVFILT_USER, 0)?;
        Ok(queue)
    }

    /// Watches for one more event.
    fn add(&self, ident: usize, filter: i16, fflags: u32) -> Result<()> {
        self.change(ident, filter, libc::EV_ADD, fflags)
    }

    fn signal(&self) {
        if let Err(e) = self.change(Self::SIGNAL, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER) {
            log::error!("cannot signal a script's event queue: {e}");
        }
    }

    fn change(&self, ident: usize, filter: i16, flags: u16, fflags: u32) -> Result<()> {
        let change = libc::kevent { ident, filter, flags, fflags, data: 0, udata: std::ptr::null_mut() };
        // SAFETY: one change is read from `change`; no events are asked for, so an error in it
        // comes back through `errno`.
        let status = unsafe { libc::kevent(self.0.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if status == -1 { Err(Error::last_os_error()) } else { Ok(()) }
    }

    /// Blocks until something happens or the time is up. `None` waits forever.
    fn wait(&self, timeout: Option<Duration>) -> Result<Woken> {
        // The kernel accepts about three years at most.
        let deadline = timeout.map(|t| Instant::now() + t.min(Duration::from_secs(86_400 * 365)));
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now())).map(|left| libc::timespec {
                tv_sec: left.as_secs().cast_signed(),
                tv_nsec: left.subsec_nanos().into(),
            });
            let limit = left.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            let nothing = libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: std::ptr::null_mut() };
            let mut events = [nothing; 2];
            // SAFETY: the kernel writes at most two events to `events` and reads `limit`, which is
            // null or points to `left`.
            let count = unsafe { libc::kevent(self.0.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), 2, limit) };
            if count == -1 {
                match Error::last_os_error() {
                    e if e.kind() == ErrorKind::Interrupted => continue,
                    e => return Err(e),
                }
            }
            let mut woken = Woken::default();
            for event in &events[..count as usize] {
                // Copied out: the struct is packed.
                let filter = event.filter;
                if filter == libc::EVFILT_USER { woken.by_signal = true } else { woken.by_event = true }
            }
            return Ok(woken);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep(seconds: &str) -> Tree {
        let mut command = Command::new("/bin/sleep");
        command.arg(seconds);
        Tree::spawn(&mut command, "sleep").unwrap()
    }

    fn is_there(pid: u32) -> bool {
        // SAFETY: signal 0 only checks.
        unsafe { libc::kill(pid.cast_signed(), 0) == 0 }
    }

    #[test]
    fn event_queue() {
        let queue = EventQueue::new().unwrap();
        let started = Instant::now();
        assert_eq!(queue.wait(Some(Duration::ZERO)).unwrap(), Woken::default());
        assert_eq!(queue.wait(Some(Duration::from_millis(60))).unwrap(), Woken::default());
        assert!(started.elapsed() >= Duration::from_millis(60));
        // From another thread, with a limit the kernel wouldn't take as it is.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                queue.signal();
            });
            assert!(queue.wait(Some(Duration::MAX)).unwrap().by_signal);
        });
        queue.signal();
        assert!(queue.wait(None).unwrap().by_signal, "stays signalled");
        assert!(queue.wait(None).unwrap().by_signal);
    }

    #[test]
    fn waiting_ends_for_the_right_reason() {
        let cancel = CancelSignal::new().unwrap();
        let mut quick = sleep("0");
        assert_eq!(quick.wait(&cancel, None), Ending::Exited);
        assert!(is_there(quick.pid()), "not reaped yet, so the id stays reserved");
        // Again, now that it has certainly ended.
        assert_eq!(quick.wait(&CancelSignal::new().unwrap(), None), Ending::Exited);
        assert_eq!(quick.exit_code(), Some(0));
        assert!(!is_there(quick.pid()));

        let cancel = CancelSignal::new().unwrap();
        let slow = sleep("31");
        assert_eq!(slow.wait(&cancel, Some(Duration::from_millis(20))), Ending::TimedOut);
        cancel.set();
        assert_eq!(slow.wait(&cancel, None), Ending::Cancelled);
    }

    #[test]
    fn dropping_a_tree_ends_it() {
        let tree = sleep("31");
        let pid = tree.pid();
        assert!(is_there(pid) && lock(&RUNNING).contains(&pid.cast_signed()));
        drop(tree);
        assert!(!is_there(pid), "neither running nor a zombie");
        assert!(!lock(&RUNNING).contains(&pid.cast_signed()));
    }

    #[test]
    fn a_blocked_read_can_be_cancelled() {
        let mut tree = sleep("31");
        let (stdout, _stderr) = tree.take_output().unwrap();
        assert!(tree.take_output().is_err(), "only once");
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| stdout.read(&mut [0; 16]));
            std::thread::sleep(Duration::from_millis(30));
            assert!(!reader.is_finished());
            stdout.cancel_read();
            assert_eq!(reader.join().unwrap().unwrap(), 0);
        });
    }

    #[test]
    fn members_never_include_ourselves_or_the_system() {
        // Our parents and siblings have nothing to do with a script.
        let tree = sleep("31");
        let pids: Vec<i32> = members(tree.leader, &HashSet::new()).into_iter().map(|m| m.pid).collect();
        assert_eq!(pids, [tree.leader]);
        // Not even if a known process has the id but not the starting time.
        let impostor = Member { pid: 1, started: None };
        assert_eq!(members(tree.leader, &HashSet::from([impostor])).len(), 1);
    }

    #[test]
    fn a_program_that_cannot_start_leaves_nothing_behind() {
        let mut command = Command::new("/definitely/not/here");
        assert_eq!(Tree::spawn(&mut command, "x").err().map(|e| e.kind()), Some(ErrorKind::NotFound));
    }
}
