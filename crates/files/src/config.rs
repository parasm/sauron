//! Index configuration.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Gitignore-style patterns that are always excluded, relative to each root.
///
/// A trailing `/` restricts a pattern to directories. Matching is case-insensitive.
pub const DEFAULT_IGNORES: &[&str] = &[
    // Windows / profile noise
    "AppData/",
    "$Recycle.Bin/",
    "System Volume Information/",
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
    // IDE state
    ".vs/",
    ".idea/",
    ".vscode-server/",
    ".DS_Store",
];

/// Configuration for a [`FileIndex`](crate::FileIndex).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIndexConfig {
    /// Directories to index recursively. Default: `%USERPROFILE%`.
    /// Roots nested inside another root are ignored.
    pub roots: Vec<PathBuf>,
    /// Extra gitignore-style globs to exclude (case-insensitive, relative to each root),
    /// on top of [`DEFAULT_IGNORES`]. E.g. `"*.log"`, `"Downloads/old/"`, `"build/"`.
    pub extra_ignores: Vec<String>,
    /// Index hidden entries (dot-names and `FILE_ATTRIBUTE_HIDDEN`). Default: `false`.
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
}

impl Default for FileIndexConfig {
    fn default() -> Self {
        Self {
            roots: std::env::var_os("USERPROFILE").map(PathBuf::from).into_iter().collect(),
            extra_ignores: Vec::new(),
            include_hidden: false,
            respect_ignore_files: true,
            rescan_interval: Duration::from_secs(30 * 60),
            cache_dir: None,
        }
    }
}

impl FileIndexConfig {
    /// Roots with trailing separators removed, duplicates and nested roots dropped.
    pub(crate) fn normalized_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> =
            self.roots.iter().map(|r| r.components().collect::<PathBuf>()).filter(|r| r.is_absolute()).collect();
        roots.sort_by_key(|r| r.components().count());
        let mut out: Vec<PathBuf> = Vec::new();
        for r in roots {
            if !out.iter().any(|o| crate::store::rel_components(o, &r).is_some()) {
                out.push(r);
            }
        }
        out
    }

    /// Settings that change what gets indexed (not when), used to validate the cache.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut h = Fnv::new();
        h.write(b"sauron-files/1");
        for r in self.normalized_roots() {
            h.write(path_key(&r).as_bytes());
            h.write(&[0]);
        }
        h.write(&[1]);
        for g in &self.extra_ignores {
            h.write(g.as_bytes());
            h.write(&[0]);
        }
        h.write(&[2, self.include_hidden as u8, self.respect_ignore_files as u8]);
        for d in DEFAULT_IGNORES {
            h.write(d.as_bytes());
        }
        h.finish()
    }

    /// True when switching from `self` to `other` requires a full rescan.
    pub(crate) fn needs_rescan(&self, other: &FileIndexConfig) -> bool {
        self.fingerprint() != other.fingerprint()
    }
}

/// Lowercased path string, used as a case-insensitive key.
pub(crate) fn path_key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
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

    #[test]
    fn nested_roots_are_dropped() {
        let cfg = FileIndexConfig {
            roots: vec![PathBuf::from(r"C:\Users\me\Documents\"), PathBuf::from(r"C:\Users\ME"), PathBuf::from("rel")],
            ..Default::default()
        };
        assert_eq!(cfg.normalized_roots(), vec![PathBuf::from(r"C:\Users\ME")]);
    }

    #[test]
    fn fingerprint_tracks_what_is_indexed() {
        let a = FileIndexConfig { roots: vec![PathBuf::from(r"C:\x")], ..Default::default() };
        let mut b = a.clone();
        b.rescan_interval = Duration::from_secs(5);
        b.cache_dir = Some(PathBuf::from(r"C:\cache"));
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert!(!a.needs_rescan(&b));
        b.extra_ignores.push("*.log".into());
        assert_ne!(a.fingerprint(), b.fingerprint());
        let mut c = a.clone();
        c.roots = vec![PathBuf::from(r"c:\X\")];
        assert_eq!(a.fingerprint(), c.fingerprint(), "roots compare case-insensitively");
        c.include_hidden = true;
        assert!(a.needs_rescan(&c));
    }
}
