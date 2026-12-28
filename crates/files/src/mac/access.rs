//! Finding out which folders may be opened, without letting the user's answer hold up the index.
//!
//! When an app first opens Documents, a cloud drive or a network disk, macOS shows a dialog and
//! `opendir` doesn't return until the user has answered, be it after lunch. A disconnected network
//! disk can block just as long. So the folders where that can happen are first opened on a thread of
//! its own, the [`Doorman`]'s. The scan waits for it for a moment, which is plenty when there is
//! nothing to ask, leaves out the folders that are still in question, and is repeated once all
//! answers are in.
//!
//! Nothing else may open such a folder first. So the walks only enter a guarded folder that the doorman
//! has opened ([`Judge`](super::fs::Judge)), and changes reported from folders in question are ignored
//! (`Control::apply_changes`).

use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use super::fs::quiet_thread;
use super::places::{cloud_folders, gates_inside, guarded_folders, same_path};
use crate::config::FileIndexConfig;
use crate::index::{LockReason, LockedFolder};
use crate::store::rel_components;

/// How long a scan waits for the answers. Without a dialog they take a millisecond.
const PATIENCE: Duration = Duration::from_millis(500);

/// What the scan and the live updates after it need to know about the folders in question. A guarded
/// folder in neither list stays closed as well: nobody has asked about it yet.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Access {
    /// Must not be opened.
    pub locked: Vec<LockedFolder>,
    /// Have been opened without trouble, roots included.
    pub open: Vec<PathBuf>,
}

/// Opens a folder and closes it again; false if that wasn't allowed.
type Open = dyn Fn(&Path) -> bool + Send + Sync;

pub(crate) struct Doorman {
    state: Arc<(Mutex<State>, Condvar)>,
    open: Arc<Open>,
    patience: Duration,
}

#[derive(Default)]
struct State {
    /// The thread is at work (or stuck in a dialog).
    asking: bool,
    /// A scan went ahead without all the answers.
    overtaken: bool,
    /// Folders without an answer yet, in the order they are asked about.
    waiting: Vec<PathBuf>,
    answers: HashMap<PathBuf, bool>,
}

fn lock(state: &(Mutex<State>, Condvar)) -> MutexGuard<'_, State> {
    state.0.lock().unwrap_or_else(|e| e.into_inner())
}

impl Doorman {
    pub(crate) fn new() -> Self {
        Self::with(PATIENCE, |folder| match std::fs::read_dir(folder) {
            Ok(_) => true,
            // Anything else, such as a missing folder, is for the walk to report.
            Err(e) => e.kind() != ErrorKind::PermissionDenied,
        })
    }

    fn with(patience: Duration, open: impl Fn(&Path) -> bool + Send + Sync + 'static) -> Self {
        Self { state: Arc::default(), open: Arc::new(open), patience }
    }

    /// Finds out which folders the next scan may open. Opens the roots and, if the configuration
    /// says so, the guarded folders below them, which can make macOS ask the user. If answers are
    /// still missing after a moment, `late` is called when they are there.
    pub(crate) fn check(
        &self,
        cfg: &FileIndexConfig,
        roots: &[PathBuf],
        home: Option<&Path>,
        late: impl FnOnce() + Send + 'static,
    ) -> Access {
        let mut ask = roots.to_vec();
        let mut not_asked = Vec::new();
        for folder in home.into_iter().flat_map(|home| guarded_folders(home).into_iter().chain(cloud_folders(home))) {
            let below_a_root = roots.iter().any(|r| rel_components(r, &folder).is_some());
            let is_root = roots.iter().any(|r| same_path(r, &folder));
            if !below_a_root || is_root || !std::fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            if cfg.protected_folders {
                ask.push(folder);
            } else {
                not_asked.push(LockedFolder { path: folder, reason: LockReason::NotAsked });
            }
        }
        let Access { mut locked, open } = self.knock(ask, late);
        // Consent may have been withdrawn while macOS was still asking.
        locked.retain(|l| !not_asked.iter().any(|n| n.path == l.path));
        not_asked.append(&mut locked);
        Access { locked: not_asked, open }
    }

    /// Opens the folders and reports which ones can be opened.
    fn knock(&self, folders: Vec<PathBuf>, late: impl FnOnce() + Send + 'static) -> Access {
        let mut state = lock(&self.state);
        // A thread that is stuck can't be stopped. It will ask for another scan when it is free.
        if !state.asking {
            *state = State { asking: true, waiting: folders.clone(), ..State::default() };
            let (shared, open, folders) = (self.state.clone(), self.open.clone(), folders.clone());
            let thread = std::thread::Builder::new().name("sauron-files-access".into());
            if let Err(e) = thread.spawn(move || ask(&shared, folders, &*open, late)) {
                log::warn!("file index: cannot check folder permissions: {e}");
                *state = State::default();
                return Access::default();
            }
        }
        let (mut state, _) = self
            .state
            .1
            .wait_timeout_while(state, self.patience, |s| s.asking)
            .unwrap_or_else(|e| e.into_inner());
        state.overtaken = state.asking;
        // The thread may still be busy with an earlier request. What is new in this one has no answer
        // either, and what is no longer part of it doesn't matter.
        let matters = |p: &&PathBuf| folders.iter().any(|f| rel_components(f, p).is_some());
        let unanswered = folders.iter().filter(|f| !state.answers.contains_key(*f));
        let waiting: BTreeSet<_> = unanswered.chain(state.waiting.iter().filter(matters)).collect();
        let answered = |wanted: bool| state.answers.iter().filter(move |(_, ok)| **ok == wanted).map(|(p, _)| p);
        let waiting = waiting.into_iter().map(|p| (p, LockReason::Waiting));
        let denied = answered(false).filter(matters).map(|p| (p, LockReason::Denied));
        let mut locked: Vec<_> =
            waiting.chain(denied).map(|(path, reason)| LockedFolder { path: path.clone(), reason }).collect();
        locked.sort_by(|a, b| a.path.cmp(&b.path));
        let mut open: Vec<_> = answered(true).cloned().collect();
        open.sort();
        Access { locked, open }
    }
}

/// The thread: opens the folders one after the other, so there is one dialog at a time.
fn ask(shared: &(Mutex<State>, Condvar), folders: Vec<PathBuf>, open: &Open, late: impl FnOnce()) {
    quiet_thread();
    for folder in folders {
        let allowed = open(&folder);
        let inside = if allowed { gates_inside(&folder) } else { Vec::new() };
        {
            let mut state = lock(shared);
            state.waiting.retain(|p| *p != folder);
            state.waiting.splice(0..0, inside.iter().cloned());
            state.answers.insert(folder, allowed);
        }
        for gate in inside {
            let allowed = open(&gate);
            let mut state = lock(shared);
            state.waiting.retain(|p| *p != gate);
            state.answers.insert(gate, allowed);
        }
    }
    let overtaken = {
        let mut state = lock(shared);
        state.asking = false;
        shared.1.notify_all();
        state.overtaken
    };
    if overtaken {
        late();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::channel;

    fn locked(folder: PathBuf, reason: LockReason) -> LockedFolder {
        LockedFolder { path: folder, reason }
    }

    /// A home folder with some of the folders in question.
    fn home() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for folder in ["Documents", "Downloads", "Projects", "Library/CloudStorage/Dropbox"] {
            std::fs::create_dir_all(t.path().join(folder)).unwrap();
        }
        t
    }

    #[test]
    fn without_consent_nothing_but_the_roots_is_opened() {
        let home = home();
        let h = home.path();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let log = opened.clone();
        let doorman = Doorman::with(PATIENCE, move |p| {
            log.lock().unwrap().push(p.to_path_buf());
            true
        });
        let cfg = FileIndexConfig { roots: vec![h.to_path_buf()], ..Default::default() };
        let got = doorman.check(&cfg, &cfg.roots, Some(h), || panic!("nobody was late"));
        let expected = ["Documents", "Downloads", "Library/CloudStorage"].map(|f| locked(h.join(f), LockReason::NotAsked));
        assert_eq!(got.locked, expected, "the ones that exist");
        assert_eq!(got.open, [h]);
        assert_eq!(*opened.lock().unwrap(), vec![h.to_path_buf()]);

        // A guarded folder that is a root itself was asked for by name.
        let documents = [h.join("Documents")];
        assert_eq!(doorman.check(&cfg, &documents, Some(h), || ()), Access { locked: vec![], open: documents.to_vec() });
        assert_eq!(opened.lock().unwrap().last(), Some(&h.join("Documents")));
    }

    #[test]
    fn with_consent_the_folders_are_opened_and_refusals_reported() {
        let home = home();
        let h = home.path();
        let denied = [h.join("Downloads"), h.join("Library/CloudStorage/Dropbox")];
        let refuse = denied.clone();
        let doorman = Doorman::with(PATIENCE, move |p| !refuse.contains(&p.to_path_buf()));
        let cfg =
            FileIndexConfig { roots: vec![h.to_path_buf()], protected_folders: true, ..Default::default() };
        let roots = [h.to_path_buf(), h.join("Library/CloudStorage")];
        let got = doorman.check(&cfg, &roots, Some(h), || panic!("nobody was late"));
        assert_eq!(got.locked, denied.map(|p| locked(p, LockReason::Denied)));
        assert_eq!(got.open, [h.to_path_buf(), h.join("Documents"), h.join("Library/CloudStorage")]);
    }

    #[test]
    fn a_slow_answer_does_not_block() {
        let home = home();
        let h = home.path();
        let (answer, wait) = channel::<bool>();
        let wait = Mutex::new(wait);
        let documents = h.join("Documents");
        let slow = documents.clone();
        let doorman = Doorman::with(Duration::from_millis(50), move |p| p != slow || wait.lock().unwrap().recv().unwrap());
        let folders = vec![h.join("Projects"), documents.clone(), h.join("Downloads")];
        let rescans = Arc::new(AtomicUsize::new(0));
        let knock = || {
            let rescans = rescans.clone();
            doorman.knock(folders.clone(), move || _ = rescans.fetch_add(1, Ordering::SeqCst))
        };
        let open_question = [documents.clone(), h.join("Downloads")].map(|p| locked(p, LockReason::Waiting));
        let expected = || Access { locked: open_question.to_vec(), open: vec![h.join("Projects")] };
        assert_eq!(knock(), expected());
        assert_eq!(knock(), expected(), "the same dialog is still up, no second one");
        assert_eq!(rescans.load(Ordering::SeqCst), 0);
        answer.send(false).unwrap();
        while rescans.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The rescan asks afresh: the user may have changed the settings since.
        answer.send(true).unwrap();
        assert_eq!(knock().locked, Vec::new());
        assert_eq!(rescans.load(Ordering::SeqCst), 1);
    }

    /// While a dialog is up, the user adds a disk and withdraws the consent for the guarded folders.
    #[test]
    fn changes_during_a_dialog_are_taken_into_account() {
        let home = home();
        let h = home.path();
        let disk = tempfile::tempdir().unwrap();
        let (answer, wait) = channel::<bool>();
        let wait = Mutex::new(wait);
        let slow = h.join("Documents");
        let opened = Arc::new(Mutex::new(Vec::new()));
        let log = opened.clone();
        let doorman = Doorman::with(Duration::from_millis(50), move |p| {
            log.lock().unwrap().push(p.to_path_buf());
            p != slow || wait.lock().unwrap().recv().unwrap()
        });
        let (rescan, rescans) = channel();
        let mut cfg = FileIndexConfig { protected_folders: true, ..Default::default() };
        let check = |cfg: &FileIndexConfig, roots: &[PathBuf]| {
            let rescan = rescan.clone();
            doorman.check(cfg, roots, Some(h), move || rescan.send(()).unwrap())
        };
        let waiting = |p: PathBuf| locked(p, LockReason::Waiting);
        let mut roots = vec![h.to_path_buf()];
        let in_question = ["Documents", "Downloads", "Library/CloudStorage"].map(|f| waiting(h.join(f)));
        assert_eq!(check(&cfg, &roots).locked, in_question);

        // Nobody knows whether the new root opens, so the scan must not try.
        roots.push(disk.path().to_path_buf());
        let got = check(&cfg, &roots);
        assert_eq!(got.locked.len(), 4);
        assert!(got.locked.contains(&waiting(roots[1].clone())), "{got:?}");
        assert_eq!(got.open, [h]);
        assert!(!opened.lock().unwrap().contains(&roots[1]), "nor has anybody else");

        // Each folder is listed once, and folders outside of the roots aren't.
        cfg.protected_folders = false;
        let not_asked = ["Documents", "Downloads", "Library/CloudStorage"].map(|f| locked(h.join(f), LockReason::NotAsked));
        assert_eq!(check(&cfg, &roots[..1]).locked, not_asked);
        assert_eq!(check(&cfg, &roots[1..]).locked, [waiting(roots[1].clone())]);

        // The answer brings about a new scan, and that one gets to the new root.
        answer.send(true).unwrap();
        rescans.recv_timeout(Duration::from_secs(10)).expect("no rescan after the answer");
        assert_eq!(check(&cfg, &roots[1..]), Access { locked: vec![], open: roots[1..].to_vec() });
        assert!(rescans.try_recv().is_err(), "one rescan is enough");
    }

    #[test]
    fn real_folders() {
        use std::os::unix::fs::PermissionsExt;
        let home = home();
        let shut = home.path().join("Projects");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let doorman = Doorman::new();
        let folders = vec![home.path().to_path_buf(), shut.clone(), home.path().join("missing")];
        assert_eq!(doorman.knock(folders, || ()).locked, [locked(shut.clone(), LockReason::Denied)]);
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}
