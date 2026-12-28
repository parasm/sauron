//! Index configuration.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::names::path_key;
use crate::store::rel_components;

/// Gitignore-style patterns that are always excluded, relative to each root: one with a slash in it
/// other than at the end (`/go/pkg/`) only matches from the root down, all others at any depth.
///
/// A trailing `/` restricts a pattern to directories. Matching is case-insensitive.
///
/// The list depends on the operating system. On macOS the user's `~/Library` isn't in it but is
/// left out all the same; see [`FileIndexConfig::roots`].
pub const DEFAULT_IGNORES: &[&str] = &[
    // Windows / profile noise
    #[cfg(windows)]
    "AppData/",
    #[cfg(windows)]
    "$Recycle.Bin/",
    #[cfg(windows)]
    "System Volume Information/",
    // macOS: trash, system folders at the top of disks, AppleDouble files, custom folder icons
    #[cfg(target_os = "macos")]
    ".Trash/",
    #[cfg(target_os = "macos")]
    ".Trashes/",
    #[cfg(target_os = "macos")]
    ".Spotlight-V100/",
    #[cfg(target_os = "macos")]
    ".fseventsd/",
    #[cfg(target_os = "macos")]
    ".DocumentRevisions-V100/",
    #[cfg(target_os = "macos")]
    ".TemporaryItems/",
    #[cfg(target_os = "macos")]
    ".localized",
    #[cfg(target_os = "macos")]
    "._*",
    #[cfg(target_os = "macos")]
    "Icon[\r]",
    // Left behind by Windows programs, also on shared and cloud folders
    "desktop.ini",
    "Thumbs.db",
    "~$*",
    // VCS
    ".git/",
    ".hg/",
    ".svn/",
    // Package managers, toolchains and their caches
    "node_modules/",
    "bower_components/",
    ".npm/",
    ".yarn/",
    ".pnpm-store/",
    ".cargo/",
    ".rustup/",
    "target/",
    ".gradle/",
    ".m2/",
    ".nuget/",
    ".dotnet/",
    ".android/",
    ".cache/",
    "__pycache__/",
    ".venv/",
    "venv/",
    ".tox/",
    ".mypy_cache/",
    ".pytest_cache/",
    ".ruff_cache/",
    ".next/",
    ".nuxt/",
    ".turbo/",
    ".parcel-cache/",
    ".terraform/",
    // macOS toolchains and caches that don't hide behind a dot
    #[cfg(target_os = "macos")]
    "DerivedData/",
    #[cfg(target_os = "macos")]
    "Pods/",
    #[cfg(target_os = "macos")]
    ".build/",
    #[cfg(target_os = "macos")]
    "site-packages/",
    #[cfg(target_os = "macos")]
    "anaconda3/",
    #[cfg(target_os = "macos")]
    "miniconda3/",
    #[cfg(target_os = "macos")]
    "miniforge3/",
    #[cfg(target_os = "macos")]
    "/go/pkg/",
    // IDE state
    ".vs/",
    ".idea/",
    ".vscode-server/",
    ".DS_Store",
];

/// Configuration for a [`FileIndex`](crate::FileIndex).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIndexConfig {
    /// Directories to index recursively. Default: the user's home folder (`%USERPROFILE%`, `~`).
    /// Roots nested inside another root are ignored.
    ///
    /// On macOS, `~/Library` below a root is left out: it holds other apps' settings, databases and
    /// caches, hundreds of thousands of files nobody looks for, some of which macOS guards with
    /// permission dialogs. The parts of it that do hold documents, iCloud Drive (`~/Library/Mobile
    /// Documents`) and the folders of other cloud services (`~/Library/CloudStorage`), are indexed
    /// as roots of their own once [`protected_folders`](Self::protected_folders) is set. A folder
    /// inside `~/Library` that is listed here is indexed too.
    pub roots: Vec<PathBuf>,
    /// Extra gitignore-style globs to exclude (case-insensitive, relative to each root),
    /// on top of [`DEFAULT_IGNORES`]. E.g. `"*.log"`, `"Downloads/old/"`, `"build/"`.
    pub extra_ignores: Vec<String>,
    /// Index hidden entries (dot-names, `FILE_ATTRIBUTE_HIDDEN` on Windows and the Finder's hidden
    /// flag on macOS). Default: `false`.
    pub include_hidden: bool,
    /// Respect `.gitignore`, `.ignore` and `.sauronignore` files found under the roots
    /// (whether or not the folder is a git repository). Default: `true`.
    pub respect_ignore_files: bool,
    /// Full rescan period, the safety net behind the file watcher.
    /// `Duration::ZERO` disables periodic rescans. Default: 30 minutes.
    pub rescan_interval: Duration,
    /// Where to persist the index (`files-index.bin`) so search works instantly at startup.
    /// `None` disables persistence. Default: `None`.
    pub cache_dir: Option<PathBuf>,
    /// macOS: also look inside the folders apps may only open after macOS has asked the user:
    /// Desktop, Documents, Downloads, the Music and TV libraries, iCloud Drive and other cloud
    /// storage. Default: `false`; Windows ignores it.
    ///
    /// Until this is set those folders are listed but never opened, so no permission dialog appears,
    /// and [`IndexStatus::locked`](crate::IndexStatus::locked) names them. Set it when the user asks
    /// for it, and keep the choice: the next scan opens the folders, and macOS shows its dialog once
    /// for each folder it has no answer for. The index doesn't wait for the answers. The same goes for
    /// a folder of that kind that appears later, such as the one of a new cloud service.
    ///
    /// A folder of that kind listed in [`roots`](Self::roots), or a root inside of one, is opened in
    /// any case: naming it is asking for it.
    pub protected_folders: bool,
}

impl Default for FileIndexConfig {
    fn default() -> Self {
        Self {
            roots: crate::sys::fs::home_dir().into_iter().collect(),
            extra_ignores: Vec::new(),
            include_hidden: false,
            respect_ignore_files: true,
            rescan_interval: Duration::from_secs(30 * 60),
            cache_dir: None,
            protected_folders: false,
        }
    }
}

impl FileIndexConfig {
    /// Roots with trailing separators removed, duplicates and nested roots dropped. On macOS the
    /// roots inside `~/Library` are added, see [`FileIndexConfig::roots`]. `home` is the user's
    /// home folder.
    pub(crate) fn normalized_roots(&self, home: Option<&Path>) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> =
            self.roots.iter().map(|r| r.components().collect::<PathBuf>()).filter(|r| r.is_absolute()).collect();
        roots.sort_by_key(|r| r.components().count());
        let apart = home.map(|home| self.set_apart(home)).unwrap_or_default();
        // Whether a walk of the root `o` comes across `r`.
        let covers = |o: &Path, r: &Path| {
            let skipped = |a: &PathBuf| is_inside(a, r) && is_inside(o, a) && !is_inside(a, o);
            is_inside(o, r) && !apart.iter().any(skipped)
        };
        let mut out: Vec<PathBuf> = Vec::new();
        for r in roots {
            if !out.iter().any(|o| covers(o, &r)) {
                out.push(r);
            }
        }
        #[cfg(target_os = "macos")]
        if self.protected_folders
            && let Some(home) = home
        {
            for cloud in crate::sys::places::cloud_folders(home) {
                let passed_over = out.iter().any(|o| is_inside(o, &cloud));
                if passed_over && !out.iter().any(|o| covers(o, &cloud)) && cloud.is_dir() {
                    out.push(cloud);
                }
            }
        }
        out
    }

    /// The folders a walk that starts outside of them doesn't enter, so that a root inside one of
    /// them isn't "nested" and has to be walked separately.
    fn set_apart(&self, home: &Path) -> Vec<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let mut apart = vec![crate::sys::places::library(home)];
            if !self.protected_folders {
                apart.extend(crate::sys::places::guarded_folders(home));
            }
            apart
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = home;
            Vec::new()
        }
    }

    /// Settings that change what gets indexed (not when), used to validate the cache.
    pub(crate) fn fingerprint(&self, home: Option<&Path>) -> u64 {
        let mut h = Fnv::new();
        h.write(b"sauron-files/1");
        for r in self.normalized_roots(home) {
            h.write(path_key(&r).as_bytes());
            h.write(&[0]);
        }
        h.write(&[1]);
        for g in &self.extra_ignores {
            h.write(g.as_bytes());
            h.write(&[0]);
        }
        h.write(&[2, self.include_hidden as u8, self.respect_ignore_files as u8]);
        #[cfg(target_os = "macos")]
        h.write(&[3, self.protected_folders as u8]);
        for d in DEFAULT_IGNORES {
            h.write(d.as_bytes());
        }
        h.finish()
    }

    /// True when switching from `self` to `other` requires a full rescan.
    pub(crate) fn needs_rescan(&self, other: &FileIndexConfig, home: Option<&Path>) -> bool {
        self.fingerprint(home) != other.fingerprint(home)
    }
}

/// Whether `path` is `folder` or below it.
fn is_inside(folder: &Path, path: &Path) -> bool {
    rel_components(folder, path).is_some()
}

/// 64-bit FNV-1a, used for fingerprints and checksums (not for security).
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    pub(crate) fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::abs;

    fn config(roots: Vec<PathBuf>) -> FileIndexConfig {
        FileIndexConfig { roots, ..Default::default() }
    }

    #[test]
    fn the_default_root_is_the_home_folder() {
        let cfg = FileIndexConfig::default();
        assert_eq!(cfg.roots.len(), 1);
        assert!(cfg.roots[0].is_absolute());
        assert!(!cfg.protected_folders, "nothing may ask for a permission by default");
        #[cfg(target_os = "macos")]
        assert_eq!(cfg.normalized_roots(crate::sys::fs::home_dir().as_deref()), cfg.roots);
    }

    #[test]
    fn nested_roots_are_dropped() {
        let mut documents = abs("Users/me/Documents").into_os_string();
        documents.push(std::path::MAIN_SEPARATOR_STR);
        let cfg = config(vec![documents.into(), abs("Users/ME"), PathBuf::from("rel")]);
        assert_eq!(cfg.normalized_roots(None), vec![abs("Users/ME")]);
    }

    #[test]
    fn fingerprint_tracks_what_is_indexed() {
        let a = config(vec![abs("x")]);
        let mut b = a.clone();
        b.rescan_interval = Duration::from_secs(5);
        b.cache_dir = Some(abs("cache"));
        assert_eq!(a.fingerprint(None), b.fingerprint(None));
        assert!(!a.needs_rescan(&b, None));
        b.extra_ignores.push("*.log".into());
        assert_ne!(a.fingerprint(None), b.fingerprint(None));
        let mut c = a.clone();
        c.roots = vec![abs("X").join("")];
        assert_eq!(a.fingerprint(None), c.fingerprint(None), "roots compare case-insensitively");
        c.include_hidden = true;
        assert!(a.needs_rescan(&c, None));
        let asked = FileIndexConfig { protected_folders: true, ..a.clone() };
        assert_eq!(a.needs_rescan(&asked, None), cfg!(target_os = "macos"));
    }

    #[test]
    #[cfg(windows)]
    fn drive_letters_compare_case_insensitively() {
        let a = config(vec![PathBuf::from(r"C:\x")]);
        let c = config(vec![PathBuf::from(r"c:\X\")]);
        assert_eq!(a.fingerprint(None), c.fingerprint(None));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn folders_in_the_library_are_roots_of_their_own() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("me");
        let drive = home.join("Library/Mobile Documents");
        std::fs::create_dir_all(&drive).unwrap();
        let roots = |cfg: &FileIndexConfig| cfg.normalized_roots(Some(&home));

        // iCloud Drive joins the home folder once the user has agreed. No other cloud service here.
        let mut cfg = config(vec![home.clone()]);
        assert_eq!(roots(&cfg), vec![home.clone()]);
        cfg.protected_folders = true;
        assert_eq!(roots(&cfg), vec![home.clone(), drive.clone()]);
        std::fs::create_dir_all(home.join("Library/CloudStorage")).unwrap();
        assert_eq!(roots(&cfg), vec![home.clone(), drive.clone(), home.join("Library/CloudStorage")]);
        // It doesn't when the roots have nothing to do with it, or already include it.
        cfg.roots = vec![home.join("Documents")];
        assert_eq!(roots(&cfg), vec![home.join("Documents")]);
        cfg.roots = vec![home.join("Library")];
        assert_eq!(roots(&cfg), vec![home.join("Library")]);

        // A folder in the library that the user listed isn't swallowed by the home folder.
        let fonts = home.join("Library/Fonts");
        let cfg = config(vec![home.clone(), home.join("Music"), fonts.clone(), fonts.join("Old")]);
        assert_eq!(roots(&cfg), vec![home.clone(), fonts]);

        // Nor is one in Documents, as long as Documents stays closed.
        let work = home.join("Documents/Work");
        let mut cfg = config(vec![home.clone(), work.clone()]);
        assert_eq!(roots(&cfg), vec![home.clone(), work]);
        cfg.protected_folders = true;
        assert_eq!(roots(&cfg)[0], home);
        assert!(!roots(&cfg).contains(&home.join("Documents/Work")));
    }
}
