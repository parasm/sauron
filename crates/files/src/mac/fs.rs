//! macOS file-system helpers. Nothing here opens files: metadata comes from `lstat`, which neither
//! downloads iCloud files nor needs a permission.

use std::cell::Cell;
use std::ffi::c_int;
use std::os::macos::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use ignore::DirEntry;

use super::packages::is_package;
use super::places::{Guarded, is_other_disk, library, same_path};
use crate::meta::{Meta, unix_secs};
use crate::walk::{Item, Verdict, WalkSettings};

/// `<sys/stat.h>`: the Finder's "hidden" flag.
const UF_HIDDEN: u32 = 0x8000;
/// `<sys/stat.h>`: only the name and attributes are on this disk (iCloud Drive with "Optimise Mac
/// Storage", other cloud services). Reading the file, or listing the folder, would fetch the rest.
const SF_DATALESS: u32 = 0x4000_0000;

/// The user's home folder.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| home.is_absolute())
}

fn meta_from(path: &Path, md: &std::fs::Metadata) -> Meta {
    let name = || path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let link = md.file_type().is_symlink();
    let package = md.is_dir() && is_package(&name());
    let cloud = md.st_flags() & SF_DATALESS != 0;
    let dir = if link { leads_to_folder(path) } else { md.is_dir() && !package };
    Meta {
        dir,
        size: if md.is_file() { md.len() } else { 0 },
        mtime: md.modified().map(unix_secs).unwrap_or(0),
        link,
        cloud,
        closed: cloud && dir,
        package,
    }
}

/// Attributes, size and modification time without opening the file.
/// `None` if the path does not exist or cannot be queried.
pub(crate) fn stat(path: &Path) -> Option<Meta> {
    std::fs::symlink_metadata(path).ok().map(|md| meta_from(path, &md))
}

/// Whether a symbolic link points to a folder. Links to other disks aren't followed: if it is a
/// network disk that has gone away, looking there can block for minutes.
fn leads_to_folder(link: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| {
        !is_on_other_disk(&resolve(link, &target)) && std::fs::metadata(link).is_ok_and(|md| md.is_dir())
    })
}

/// The path a link points to, by looking at the text only.
fn resolve(link: &Path, target: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in link.parent().unwrap_or(Path::new("/")).join(target).components() {
        match c {
            Component::ParentDir => _ = out.pop(),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

fn is_on_other_disk(path: &Path) -> bool {
    path.ancestors().any(is_other_disk)
}

/// Decides what a walk does with the entries it finds.
pub(crate) struct Judge {
    settings: WalkSettings,
    library: Option<PathBuf>,
    guarded: Option<Guarded>,
    /// The disks the walk may enter: the one it starts on and the startup disk, which is two
    /// volumes, one for the system and one for everything else.
    disks: Vec<u64>,
}

impl Judge {
    pub(crate) fn new(settings: &WalkSettings, root: &Path, _listing: bool) -> Self {
        let disk = |p: &Path| std::fs::metadata(p).ok().map(|md| md.st_dev());
        Self {
            settings: settings.clone(),
            library: settings.home.as_deref().map(library),
            guarded: settings.home.as_deref().map(Guarded::new),
            disks: [root, Path::new("/"), Path::new("/System/Volumes/Data")].into_iter().filter_map(disk).collect(),
        }
    }

    pub(crate) fn verdict(&self, e: &DirEntry) -> Verdict {
        let Ok(md) = e.metadata() else { return Verdict::Unreadable };
        let path = e.path();
        // Dot-names are left out by the `ignore` crate.
        if md.st_flags() & UF_HIDDEN != 0 && !self.settings.include_hidden {
            return Verdict::Skip;
        }
        if md.is_dir() && self.library.as_deref().is_some_and(|l| same_path(l, path)) {
            return Verdict::Skip;
        }
        let mut meta = meta_from(path, &md);
        if meta.descendable() {
            meta.closed = is_other_disk(path)
                || !self.disks.contains(&md.st_dev())
                || self.settings.closed.iter().any(|c| same_path(c, path))
                // Opening a guarded folder is up to the `Doorman`, also when it has just appeared.
                || self.guarded.as_ref().is_some_and(|g| g.contains(path))
                    && !self.settings.open.iter().any(|o| same_path(o, path));
        }
        if meta.descendable() { Verdict::Enter(meta) } else { Verdict::Leaf(meta) }
    }
}

/// Whether a walk left this folder closed only because nobody has asked about it yet: it is guarded and
/// wasn't there at the last scan. Examples are the folder of a cloud service that has just been set
/// up, and `~/Movies/TV` when the TV app is used for the first time.
pub(crate) fn is_unasked(item: &Item, settings: &WalkSettings) -> bool {
    item.meta.closed
        && settings.home.as_deref().is_some_and(|home| Guarded::new(home).contains(&item.path))
        && !settings.closed.iter().chain(&settings.open).any(|known| same_path(known, &item.path))
}

/// How `ignore`'s parallel walker has to be given a root: it doesn't follow a root that is a link,
/// unless the path ends in a slash.
pub(crate) fn walkable(root: &Path) -> PathBuf {
    let is_link = std::fs::symlink_metadata(root).is_ok_and(|md| md.file_type().is_symlink());
    if is_link { root.join("") } else { root.to_path_buf() }
}

// `<pthread/qos.h>` and `<sys/resource.h>`; the `libc` crate has neither.
unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: c_int) -> c_int;
    fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
}
const QOS_CLASS_UTILITY: u32 = 0x11;
const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
const IOPOL_SCOPE_THREAD: c_int = 1;
const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: c_int = 1;

/// Makes the calling thread one of the index's, for the rest of its life:
///
/// * It gets the "utility" quality of service: the processor and the disk serve apps in use first,
///   and on Apple silicon the efficiency cores do most of the work. The class below, "background",
///   is for work nobody waits for. macOS can slow it down so much that a thread holding the index's
///   lock would hold up a search.
/// * The kernel doesn't download cloud files on its behalf; opening one fails instead. The walk
///   doesn't open any, but `ignore` reads `.gitignore` files.
pub(crate) fn quiet_thread() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if DONE.replace(true) {
        return;
    }
    // SAFETY: both calls only change properties of the calling thread and take plain numbers.
    let (qos, policy) = unsafe {
        (
            pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0),
            setiopolicy_np(
                IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                IOPOL_SCOPE_THREAD,
                IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
            ),
        )
    };
    if qos != 0 || policy != 0 {
        log::debug!("file index: thread settings refused (priority {qos}, cloud files {policy})");
    }
}

/// Lowers the calling thread's priority, see [`quiet_thread`].
pub(crate) fn enter_background_mode() {
    quiet_thread();
}

/// Nothing to do: the only threads that enter it are the index's own.
pub(crate) fn leave_background_mode() {}

/// Runs [`quiet_thread`] on every thread of a parallel walk before it touches the disk.
///
/// macOS threads don't inherit these settings, and `ignore` offers no hook for the start of its
/// threads. But it passes the path `-` ("standard input") on to the visitor without looking at the
/// disk. So the walk starts with one `-` per thread in front of the root. A thread that has taken
/// one waits here for the others, so no thread can take two, and none gets to the root first.
pub(crate) struct LineUp {
    threads: usize,
    arrived: Mutex<usize>,
    complete: Condvar,
}

impl LineUp {
    /// Only a precaution against waiting for a thread that could not be started.
    const PATIENCE: Duration = Duration::from_secs(1);

    pub(crate) fn new(threads: usize) -> Self {
        Self { threads, arrived: Mutex::new(0), complete: Condvar::new() }
    }

    /// The visitor calls this for each `-`.
    pub(crate) fn arrive(&self) {
        quiet_thread();
        let mut arrived = self.arrived.lock().unwrap_or_else(|e| e.into_inner());
        *arrived += 1;
        if *arrived >= self.threads {
            self.complete.notify_all();
        } else {
            drop(self.complete.wait_timeout_while(arrived, Self::PATIENCE, |n| *n < self.threads));
        }
    }
}

/// Current process working set (resident memory) in bytes (diagnostics only).
pub fn working_set_bytes() -> Option<usize> {
    let pid = i32::try_from(std::process::id()).ok()?;
    sauron_mac::process::get(pid).and_then(|p| usize::try_from(p.resident_bytes).ok()).filter(|b| *b > 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    unsafe extern "C" {
        fn qos_class_self() -> u32;
        fn getiopolicy_np(iotype: c_int, scope: c_int) -> c_int;
    }

    /// Whether [`quiet_thread`] has taken effect on this thread, according to the kernel.
    pub(crate) fn is_quiet() -> bool {
        // SAFETY: plain queries about the calling thread.
        unsafe {
            qos_class_self() == QOS_CLASS_UTILITY
                && getiopolicy_np(IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES, IOPOL_SCOPE_THREAD)
                    == IOPOL_MATERIALIZE_DATALESS_FILES_OFF
        }
    }

    /// Sets the Finder's hidden flag.
    pub(crate) fn hide(path: &Path) {
        assert!(Command::new("/usr/bin/chflags").arg("hidden").arg(path).status().unwrap().success());
    }

    #[test]
    fn stat_reads_metadata_of_temp_entries() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        fs::write(&f, [0u8; 1500]).unwrap();
        let m = stat(&f).unwrap();
        assert!(!m.dir && !m.package && !m.cloud && !m.link);
        assert_eq!(m.size, 1500);
        assert!(m.mtime > 1_600_000_000);
        let d = stat(dir.path()).unwrap();
        assert!(d.dir && d.descendable());
        assert_eq!(d.size, 0);
        assert!(stat(&dir.path().join("missing")).is_none());

        let app = dir.path().join("Tool.app");
        fs::create_dir(&app).unwrap();
        let m = stat(&app).unwrap();
        assert!(m.package && !m.dir && !m.descendable());
        // Only folders can be packages.
        fs::write(dir.path().join("server.key"), b"x").unwrap();
        assert!(!stat(&dir.path().join("server.key")).unwrap().package);
    }

    #[test]
    fn links_are_entries_that_say_where_they_lead() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("folder")).unwrap();
        fs::write(t.path().join("file"), b"12345").unwrap();
        let link = |name: &str, target: &str| {
            symlink(target, t.path().join(name)).unwrap();
            stat(&t.path().join(name)).unwrap()
        };
        let to_folder = link("a", "folder");
        assert!(to_folder.dir && to_folder.link && !to_folder.descendable());
        let to_file = link("b", "./file");
        assert!(!to_file.dir && to_file.link);
        assert_eq!(to_file.size, 0);
        assert!(!link("broken", "nothing").dir);
        assert!(!link("self", "self").dir);
        assert!(!link("disk", "/Volumes").dir, "not looked at");
    }

    #[test]
    fn links_to_other_disks_are_recognised_by_their_text() {
        let target = |link: &str, target: &str| resolve(Path::new(link), Path::new(target));
        assert_eq!(target("/Users/me/a", "b/./c"), Path::new("/Users/me/b/c"));
        assert_eq!(target("/Users/me/a", "../../Volumes/NAS/x"), Path::new("/Volumes/NAS/x"));
        assert_eq!(target("/Users/me/a", "../../../../Volumes"), Path::new("/Volumes"));
        assert!(is_on_other_disk(Path::new("/Volumes/NAS/x")));
        assert!(!is_on_other_disk(Path::new("/Users/me/Volumes/x")));
    }

    #[test]
    fn a_quiet_thread_yields_and_never_downloads() {
        std::thread::spawn(|| {
            assert!(!is_quiet());
            quiet_thread();
            assert!(is_quiet());
            std::thread::spawn(|| assert!(!is_quiet(), "not inherited, hence LineUp")).join().unwrap();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn working_set_is_known() {
        let bytes = working_set_bytes().unwrap();
        assert!(bytes > 1 << 20, "{bytes}");
    }
}
