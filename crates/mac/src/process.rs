//! Processes: the list, app names, ending them.
//!
//! The list comes from the kernel (`sysctl` and `libproc`) and needs no permission. For other
//! users' processes, root's included, macOS gives the path and name but not CPU or memory use;
//! those read as zero.

use std::ffi::{OsStr, OsString, c_int, c_void};
use std::mem::{offset_of, size_of};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use objc2::rc::autoreleasepool;
use objc2_foundation::NSString;

use crate::{Error, Result};

/// The name Sauron shows and stores for a program, given the path of its executable (or of the
/// app itself).
///
/// It is the name of the *outermost* `.app` bundle in the path, without the extension, so a
/// browser and all its helper processes share one name (`Google Chrome`), and tools inside Xcode
/// count as `Xcode`. Without a bundle it is the executable's file name (`node`). Bytes that aren't
/// UTF-8 are replaced. An empty path, or `/`, gives an empty name.
///
/// This only looks at the path; the disk isn't touched.
pub fn app_name_for_path(path: &Path) -> String {
    path.components()
        .find_map(|c| bundle_stem(c.as_os_str()))
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// The outermost `.app` bundle in the path, if there is one. Only looks at the path.
pub fn bundle_path(path: &Path) -> Option<PathBuf> {
    let mut bundle = PathBuf::new();
    for component in path.components() {
        bundle.push(component);
        if bundle_stem(component.as_os_str()).is_some() {
            return Some(bundle);
        }
    }
    None
}

/// `Safari` for `Safari.app`; `None` when the name isn't that of an app bundle.
fn bundle_stem(name: &OsStr) -> Option<String> {
    let name = name.to_string_lossy();
    let (stem, extension) = name.rsplit_once('.')?;
    (extension.eq_ignore_ascii_case("app") && !stem.is_empty()).then(|| stem.to_owned())
}

/// Whether two app names mean the same app. Used wherever the user's configuration (excluded
/// apps, triggers, kill lists) meets a running program.
///
/// Case, surrounding spaces and a trailing `.app` or `.exe` don't matter, so lists written on
/// Windows keep working. A path counts as its [`app_name_for_path`]. A bundle identifier matches
/// itself and the app names it spells: `com.google.Chrome` is `Google Chrome` (and `Chrome`),
/// `com.apple.Safari` is `Safari`.
///
/// Some identifiers say nothing about the name (`com.tinyspeck.slackmacgap` is Slack). Where the
/// running app is at hand, compare with [`crate::app::RunningApp::is`], which knows its real
/// identifier; [`crate::app::resolve_name`] turns any installed app's identifier into its name.
///
/// Empty names match nothing, not even each other.
pub fn same_app(a: &str, b: &str) -> bool {
    let (a, b) = (normalized(a), normalized(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b
        || match (is_bundle_id(&a), is_bundle_id(&b)) {
            (true, false) => identifier_spells(&a, &b),
            (false, true) => identifier_spells(&b, &a),
            _ => false,
        }
}

/// Lower-case name without path and extension.
fn normalized(name: &str) -> String {
    let name = name.trim();
    let name = if name.contains('/') { app_name_for_path(Path::new(name)) } else { name.to_owned() };
    let mut lower = name.trim().to_lowercase();
    if !lower.is_ascii() {
        // `é` may be one character or two, depending on who wrote it; use the one.
        lower = autoreleasepool(|_| NSString::from_str(&lower).precomposedStringWithCanonicalMapping().to_string());
    }
    let stem = lower.strip_suffix(".app").or_else(|| lower.strip_suffix(".exe")).unwrap_or(&lower);
    stem.trim_end().to_owned()
}

/// `com.google.chrome`: three or more parts of letters, digits, hyphens and underscores. (Two
/// parts are too easily a plain name: `zoom.us`, `node.js`.)
pub(crate) fn is_bundle_id(name: &str) -> bool {
    name.split('.').count() >= 3
        && name
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// Whether the end of a bundle identifier reads as the name: `com.google.chrome` spells `chrome`
/// and `google chrome`. The first part (`com`) is never a name.
fn identifier_spells(identifier: &str, name: &str) -> bool {
    let squeeze = |s: &str| -> String { s.chars().filter(|c| c.is_alphanumeric()).collect() };
    let name = squeeze(name);
    if name.is_empty() {
        return false;
    }
    let mut spelled = String::new();
    for part in identifier.split('.').skip(1).collect::<Vec<_>>().into_iter().rev() {
        spelled.insert_str(0, &squeeze(part));
        if spelled == name {
            return true;
        }
    }
    false
}

/// One running process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    /// Process id.
    pub pid: i32,
    /// Parent process id. Apps are children of `launchd` (1), also when Sauron started them.
    pub ppid: i32,
    /// Effective user id of the owner; 0 is root.
    pub uid: u32,
    /// Full path of the executable. `None` for the kernel and in the rare cases macOS keeps it.
    pub path: Option<PathBuf>,
    /// [`app_name_for_path`], or the kernel's (possibly cut off) command name without a path.
    pub name: String,
    /// When it started.
    pub started: Option<SystemTime>,
    /// Physical memory in use; 0 for other users' processes.
    pub resident_bytes: u64,
    /// User and system CPU time used so far; 0 for other users' processes. Two samples give the
    /// current load.
    pub cpu_time: Duration,
}

/// Every running process, in ascending pid order, the kernel (pid 0) included. Processes that
/// have ended but haven't been reaped by their parent (zombies) are left out. Takes a few
/// milliseconds for several hundred processes.
pub fn list() -> Vec<Process> {
    let mut all: Vec<Process> = kernel_records(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL])
        .iter()
        .filter_map(KernelRecord::describe)
        .collect();
    all.sort_by_key(|p| p.pid);
    all
}

/// The ids of all running processes, ascending; cheaper than [`list`].
pub(crate) fn pids() -> Vec<i32> {
    let mut pids: Vec<i32> = kernel_records(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL])
        .iter()
        .filter(|r| !r.is_zombie())
        .map(|r| r.pid)
        .collect();
    pids.sort_unstable();
    pids
}

/// The process with this id, or `None` when there is none (or only its unreaped remains).
pub fn get(pid: i32) -> Option<Process> {
    kernel_record(pid)?.describe()
}

/// Whether a process with this id is running.
pub fn exists(pid: i32) -> bool {
    kernel_record(pid).is_some_and(|r| !r.is_zombie())
}

/// Whether the process runs as root. `false` when it doesn't exist.
pub fn is_root(pid: i32) -> bool {
    kernel_record(pid).is_some_and(|r| r.uid() == 0)
}

/// Asks the process to end (`SIGTERM`). Most programs clean up and quit; they may also ignore it.
/// For apps with windows [`crate::app::quit_pid`] is kinder: it lets them offer to save.
///
/// Refuses pids up to 1 (which mean the kernel, `launchd` or whole groups of processes) and Sauron
/// itself.
pub fn terminate(pid: i32) -> Result<()> {
    signal(pid, libc::SIGTERM)
}

/// Ends the process at once (`SIGKILL`); unsaved work is lost. Refuses the same pids as
/// [`terminate`].
pub fn kill(pid: i32) -> Result<()> {
    signal(pid, libc::SIGKILL)
}

fn signal(pid: i32, signal: c_int) -> Result<()> {
    if pid <= 1 {
        return Err(Error::NotSupported("system processes can't be ended"));
    }
    if pid == own_pid() {
        return Err(Error::NotSupported("Sauron doesn't end itself"));
    }
    // SAFETY: plain system call; `pid` is a single process, checked above.
    if unsafe { libc::kill(pid, signal) } == 0 {
        return Ok(());
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Err(Error::NotFound),
        code => Err(Error::Os(code.unwrap_or(libc::EINVAL), "ending the process")),
    }
}

pub(crate) fn own_pid() -> i32 {
    // SAFETY: always succeeds.
    unsafe { libc::getpid() }
}

// ---------------------------------------------------------------------------------------------
// Kernel interface
// ---------------------------------------------------------------------------------------------

/// The parts of `struct kinfo_proc` (<sys/sysctl.h>) we read, with the gaps spelled out. `libc`
/// doesn't define it; the offsets are those of the 64-bit SDK headers, the same on Intel and Apple
/// silicon, and `own_process_agrees_with_other_sources` checks them against the running system.
#[repr(C)]
#[derive(Clone, Copy)]
struct KernelRecord {
    /// `kp_proc.p_starttime`: seconds and microseconds.
    start_seconds: i64,
    start_micros: i32,
    _gap1: [u8; 24],
    /// `kp_proc.p_stat`
    status: u8,
    _gap2: [u8; 3],
    /// `kp_proc.p_pid`
    pid: i32,
    _gap3: [u8; 199],
    /// `kp_proc.p_comm`, NUL-terminated.
    command: [u8; 17],
    _gap4: [u8; 160],
    /// `kp_eproc.e_ucred.cr_uid`
    effective_uid: u32,
    _gap5: [u8; 136],
    /// `kp_eproc.e_ppid`
    ppid: i32,
    _gap6: [u8; 84],
}

const _: () = {
    assert!(size_of::<KernelRecord>() == 648);
    assert!(offset_of!(KernelRecord, status) == 36);
    assert!(offset_of!(KernelRecord, pid) == 40);
    assert!(offset_of!(KernelRecord, command) == 243);
    assert!(offset_of!(KernelRecord, effective_uid) == 420);
    assert!(offset_of!(KernelRecord, ppid) == 560);
};

/// `SZOMB`: ended, waiting to be reaped.
const ZOMBIE: u8 = 5;

impl KernelRecord {
    fn is_zombie(&self) -> bool {
        self.status == ZOMBIE
    }

    fn uid(&self) -> u32 {
        self.effective_uid
    }

    fn command(&self) -> String {
        let end = self.command.iter().position(|&b| b == 0).unwrap_or(self.command.len());
        String::from_utf8_lossy(&self.command[..end]).into_owned()
    }

    fn started(&self) -> Option<SystemTime> {
        let seconds = u64::try_from(self.start_seconds).ok().filter(|&s| s > 0)?;
        let micros = u64::try_from(self.start_micros).ok()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds) + Duration::from_micros(micros))
    }

    fn describe(&self) -> Option<Process> {
        if self.is_zombie() {
            return None;
        }
        let path = executable_path(self.pid);
        let name = path.as_deref().map(app_name_for_path).filter(|n| !n.is_empty()).unwrap_or_else(|| self.command());
        let (resident_bytes, cpu_time) = usage(self.pid).unwrap_or_default();
        Some(Process {
            pid: self.pid,
            ppid: self.ppid,
            uid: self.uid(),
            path,
            name,
            started: self.started(),
            resident_bytes,
            cpu_time,
        })
    }
}

/// Runs a `KERN_PROC` query.
fn kernel_records(mib: &[c_int]) -> Vec<KernelRecord> {
    const RECORD: usize = size_of::<KernelRecord>();
    // Processes may start between the two calls, so ask for room to spare and retry when even
    // that wasn't enough (ENOMEM).
    for _ in 0..4 {
        let mut bytes = 0usize;
        // SAFETY: with a null buffer, sysctl only writes the needed size.
        let sized = unsafe {
            libc::sysctl(
                mib.as_ptr().cast_mut(),
                mib.len() as u32,
                std::ptr::null_mut(),
                &raw mut bytes,
                std::ptr::null_mut(),
                0,
            )
        };
        if sized != 0 {
            return Vec::new();
        }
        let mut records: Vec<KernelRecord> = Vec::with_capacity(bytes / RECORD + 32);
        bytes = records.capacity() * RECORD;
        // SAFETY: the buffer has `bytes` writable bytes; the kernel writes whole records and sets
        // `bytes` to the number of bytes written. Every bit pattern is a valid KernelRecord.
        unsafe {
            let filled = libc::sysctl(
                mib.as_ptr().cast_mut(),
                mib.len() as u32,
                records.as_mut_ptr().cast(),
                &raw mut bytes,
                std::ptr::null_mut(),
                0,
            );
            if filled == 0 {
                records.set_len(bytes / RECORD);
                return records;
            }
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
            break;
        }
    }
    Vec::new()
}

fn kernel_record(pid: i32) -> Option<KernelRecord> {
    if pid < 0 {
        return None;
    }
    kernel_records(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid]).into_iter().find(|r| r.pid == pid)
}

fn executable_path(pid: i32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as large as we say, and as large as the call demands.
    let length = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast::<c_void>(), buffer.len() as u32) };
    let length = usize::try_from(length).ok().filter(|&n| n > 0)?;
    buffer.truncate(length);
    Some(PathBuf::from(OsString::from_vec(buffer)))
}

/// Resident memory and CPU time; `None` for processes we may not inspect.
fn usage(pid: i32) -> Option<(u64, Duration)> {
    let size = size_of::<libc::proc_taskinfo>() as c_int;
    // SAFETY: an all-zero proc_taskinfo is valid (plain integers); the call writes at most `size`
    // bytes and returns how many it wrote.
    unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let written = libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size);
        (written == size).then(|| {
            let ticks = info.pti_total_user.saturating_add(info.pti_total_system);
            (info.pti_resident_size, ticks_to_duration(ticks))
        })
    }
}

/// The kernel reports CPU time in "mach" ticks. They are nanoseconds on Intel, but 125/3 ns on
/// Apple silicon, where forgetting this makes everything look 40 times idler than it is.
fn ticks_to_duration(ticks: u64) -> Duration {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    let (numerator, denominator) = *TIMEBASE.get_or_init(|| {
        let mut base = MachTimebase { numer: 0, denom: 0 };
        // SAFETY: writes the two fields.
        let status = unsafe { mach_timebase_info(&raw mut base) };
        if status == 0 && base.denom != 0 { (base.numer, base.denom) } else { (1, 1) }
    });
    scale_ticks(ticks, numerator, denominator)
}

fn scale_ticks(ticks: u64, numerator: u32, denominator: u32) -> Duration {
    let nanos = u128::from(ticks) * u128::from(numerator) / u128::from(denominator.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// `mach_timebase_info` (<mach/mach_time.h>); the `libc` crate has deprecated its version.
#[repr(C)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebase) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command};
    use std::time::Instant;

    fn name(path: &str) -> String {
        app_name_for_path(Path::new(path))
    }

    /// A child that is killed and reaped when the test ends, however it ends.
    struct Sleeper(Child);

    impl Sleeper {
        fn spawn() -> Self {
            Self(Command::new("/bin/sleep").arg("60").spawn().expect("sleep"))
        }
        fn pid(&self) -> i32 {
            self.0.id() as i32
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn names_come_from_the_outermost_bundle() {
        assert_eq!(name("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"), "Google Chrome");
        assert_eq!(
            name(
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/131/\
                 Helpers/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)"
            ),
            "Google Chrome"
        );
        assert_eq!(
            name("/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app/Contents/MacOS/Simulator"),
            "Xcode"
        );
        assert_eq!(name("/Applications/Visual Studio Code.app/Contents/MacOS/Electron"), "Visual Studio Code");
        assert_eq!(name("/Applications/zoom.us.app/Contents/MacOS/zoom.us"), "zoom.us");
    }

    #[test]
    fn names_of_bundles_and_plain_programs() {
        assert_eq!(name("/Applications/Safari.app"), "Safari");
        assert_eq!(name("/Applications/Safari.app/"), "Safari");
        assert_eq!(name("/Applications/SHOUT.APP/Contents/MacOS/shout"), "SHOUT");
        assert_eq!(name("/opt/homebrew/bin/node"), "node");
        assert_eq!(name("/usr/libexec/trustd/"), "trustd");
        assert_eq!(name("node"), "node");
        assert_eq!(name("/usr/local/bin/python3.12"), "python3.12");
        assert_eq!(name("/Users/me/my.apps/tool"), "tool", "only the extension `app` counts");
        assert_eq!(name("/tmp/.app/tool"), "tool", "a hidden folder called .app is no bundle");
        assert_eq!(name(""), "");
        assert_eq!(name("/"), "");
    }

    #[test]
    fn names_survive_bytes_that_are_not_utf8() {
        let path = PathBuf::from(OsString::from_vec(b"/Applications/Caf\xe9.app/Contents/MacOS/x".to_vec()));
        assert_eq!(app_name_for_path(&path), "Caf\u{fffd}");
        let path = PathBuf::from(OsString::from_vec(b"/opt/\xff\xfe/tool\xff".to_vec()));
        assert_eq!(app_name_for_path(&path), "tool\u{fffd}");
    }

    #[test]
    fn bundle_paths() {
        let helper = "/Applications/A.app/Contents/Frameworks/B.app/Contents/MacOS/B";
        assert_eq!(bundle_path(Path::new(helper)), Some(PathBuf::from("/Applications/A.app")));
        assert_eq!(bundle_path(Path::new("/Applications/A.app/")), Some(PathBuf::from("/Applications/A.app")));
        assert_eq!(bundle_path(Path::new("/usr/bin/true")), None);
    }

    #[test]
    fn same_app_ignores_case_and_extensions() {
        assert!(same_app("Google Chrome", "google chrome"));
        assert!(same_app("Google Chrome.app", "Google Chrome"));
        assert!(same_app("steam.exe", "Steam"));
        assert!(same_app("Steam.EXE", "steam.app"));
        assert!(same_app(" Notes ", "Notes"));
        assert!(same_app("/Applications/Notes.app", "notes"));
        assert!(same_app("/Applications/Notes.app/Contents/MacOS/Notes", "Notes.app"));
        assert!(same_app("ÉDITEUR", "éditeur"));
        assert!(same_app("Cafe\u{301}.app", "Café"), "two spellings of é");
        assert!(!same_app("Notes", "Note"));
        assert!(!same_app("Chrome", "Google Chrome"));
        assert!(!same_app("", ""));
        assert!(!same_app(".app", ".exe"));
        assert!(!same_app("", "Notes"));
    }

    #[test]
    fn same_app_accepts_bundle_identifiers() {
        assert!(same_app("com.google.Chrome", "Google Chrome"));
        assert!(same_app("Google Chrome.app", "com.google.chrome"));
        assert!(same_app("com.google.Chrome", "COM.GOOGLE.CHROME"));
        assert!(same_app("com.apple.Safari", "Safari"));
        assert!(same_app("com.microsoft.Word", "Microsoft Word"));
        assert!(same_app("com.1password.1password", "1Password"));
        assert!(same_app("org.keepassxc.keepassxc", "KeePassXC"));
        assert!(!same_app("com.google.Chrome", "com.google.Chrome.canary"));
        assert!(!same_app("com.google.Chrome", "Google"), "the end of the identifier must be included");
        assert!(!same_app("com.apple.Safari", "com"));
        assert!(!same_app("com.tinyspeck.slackmacgap", "Slack"), "needs RunningApp::is or resolve_name");
        assert!(!same_app("com.apple.Safari", "!?"), "a name without letters matches nothing");
    }

    #[test]
    fn dotted_names_are_not_identifiers() {
        assert!(is_bundle_id("com.apple.safari"));
        assert!(!is_bundle_id("zoom.us"));
        assert!(!is_bundle_id("node.js"));
        assert!(!is_bundle_id("my.app name.x"));
        assert!(!is_bundle_id("a..b"));
        assert!(same_app("zoom.us", "zoom.us.app"));
        assert!(same_app("us.zoom.xos", "us.zoom.xos"));
    }

    #[test]
    fn own_process_agrees_with_other_sources() {
        let me = get(own_pid()).expect("this process");
        assert_eq!(me.pid as u32, std::process::id());
        assert_eq!(me.ppid as u32, std::os::unix::process::parent_id());
        // SAFETY: always succeeds.
        assert_eq!(me.uid, unsafe { libc::geteuid() });
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert_eq!(me.path.as_deref().map(|p| p.canonicalize().unwrap()), Some(exe.clone()));
        assert_eq!(me.name, app_name_for_path(&exe));
        let age = SystemTime::now().duration_since(me.started.unwrap()).unwrap();
        assert!(age < Duration::from_secs(3600), "started {age:?} ago");
        assert!(me.resident_bytes > 500_000, "{}", me.resident_bytes);
        // The kernel's own name for us starts like the file name (it is cut at 16 bytes).
        let command = kernel_record(own_pid()).unwrap().command();
        assert!(!command.is_empty() && exe.file_name().unwrap().to_string_lossy().starts_with(&command), "{command}");
    }

    #[test]
    fn cpu_time_is_in_real_time_units() {
        fn rusage() -> Duration {
            // SAFETY: getrusage fills in the zeroed structure.
            unsafe {
                let mut usage: libc::rusage = std::mem::zeroed();
                libc::getrusage(libc::RUSAGE_SELF, &raw mut usage);
                let t = |v: libc::timeval| Duration::new(v.tv_sec as u64, v.tv_usec as u32 * 1000);
                t(usage.ru_utime) + t(usage.ru_stime)
            }
        }
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed() < Duration::from_millis(150) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let before = rusage();
        let ours = get(own_pid()).unwrap().cpu_time;
        let after = rusage();
        assert!(before >= Duration::from_millis(20), "burned {before:?}");
        let slack = Duration::from_millis(30);
        assert!(ours + slack >= before && ours <= after + slack, "{before:?} <= {ours:?} <= {after:?}");
    }

    #[test]
    fn tick_conversion() {
        assert_eq!(scale_ticks(24_000_000, 125, 3), Duration::from_secs(1), "Apple silicon: 24 MHz");
        assert_eq!(scale_ticks(1_000_000_000, 1, 1), Duration::from_secs(1), "Intel");
        // 100 years of ticks must not overflow.
        assert_eq!(scale_ticks(24_000_000 * 3_153_600_000, 125, 3), Duration::from_secs(3_153_600_000));
    }

    #[test]
    fn lists_our_children_and_the_system() {
        let child = Sleeper::spawn();
        let all = list();
        let listed = all.iter().find(|p| p.pid == child.pid()).expect("the child is listed");
        assert_eq!(listed.name, "sleep");
        assert_eq!(listed.path.as_deref(), Some(Path::new("/bin/sleep")));
        assert_eq!(listed.ppid, own_pid());
        let launchd = all.iter().find(|p| p.pid == 1).expect("launchd");
        assert_eq!((launchd.uid, launchd.name.as_str()), (0, "launchd"));
        assert_eq!(launchd.path.as_deref(), Some(Path::new("/sbin/launchd")), "paths of root's processes are readable");
        assert!(all.is_sorted_by_key(|p| p.pid));
        assert!(is_root(1));
        assert!(!is_root(child.pid()) || is_root(own_pid()));
    }

    #[test]
    fn terminate_and_kill_end_a_child() {
        use std::os::unix::process::ExitStatusExt;
        for (end, signal) in [(terminate as fn(i32) -> Result<()>, libc::SIGTERM), (kill, libc::SIGKILL)] {
            let mut child = Sleeper::spawn();
            let pid = child.pid();
            assert!(exists(pid));
            end(pid).unwrap();
            // Until we wait for it the child is a zombie, which must count as gone.
            let t = Instant::now();
            while get(pid).is_some() && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!exists(pid) && get(pid).is_none());
            assert_eq!(child.0.wait().unwrap().signal(), Some(signal));
            assert_eq!(end(pid), Err(Error::NotFound));
        }
    }

    #[test]
    fn refuses_to_end_the_system_or_itself() {
        for pid in [1, 0, -1, -500, i32::MIN, own_pid()] {
            assert!(matches!(terminate(pid), Err(Error::NotSupported(_))), "{pid}");
            assert!(matches!(kill(pid), Err(Error::NotSupported(_))), "{pid}");
        }
    }

    #[test]
    fn missing_processes() {
        for pid in [-1, i32::MIN, i32::MAX, 0x7fff_fff0] {
            assert!(get(pid).is_none() && !exists(pid) && !is_root(pid), "{pid}");
        }
    }

    #[test]
    fn listing_is_quick() {
        let t = Instant::now();
        let n = list().len();
        println!("{n} processes in {:?}", t.elapsed());
        assert!(n > 20);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
