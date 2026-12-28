//! Compact in-memory index: one 24-byte record per entry, one shared name arena and a
//! hash map from `(parent, name)` to entry for path lookups. Names are looked up the way the file
//! system does it, see [`crate::names`].
//!
//! Invariant: an entry's parent always has a *smaller* index than the entry (children
//! are only appended after their parent exists). Removal marks entries deleted
//! (tombstones); a full rescan or [`Store::compacted`] drops them.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Component, Path, PathBuf};

use crate::meta::Meta;
use crate::names::{feed_key, is_composed, same_name};

/// Parent value meaning "directly under root `n`": `ROOT_BIT | n`.
pub(crate) const ROOT_BIT: u32 = 0x8000_0000;

pub(crate) const F_DIR: u8 = 1;
pub(crate) const F_DELETED: u8 = 2;
pub(crate) const F_ASCII: u8 = 4;
pub(crate) const F_CLOUD: u8 = 8;
pub(crate) const F_LINK: u8 = 16;
/// A directory whose contents are left out, see [`Meta::closed`].
pub(crate) const F_CLOSED: u8 = 32;
/// A macOS package, see [`Meta::package`].
pub(crate) const F_PACKAGE: u8 = 64;
/// The name has to go through [`crate::names::compose`] before it is matched or shown.
pub(crate) const F_DECOMPOSED: u8 = 128;

/// One file or directory. 24 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct Entry {
    /// Byte offset of the name in [`Store::names`].
    pub name_off: u32,
    /// Parent entry index, or `ROOT_BIT | root`.
    pub parent: u32,
    /// File size in bytes (0 for directories).
    pub size: u64,
    /// Last write, Unix seconds (0 = unknown).
    pub mtime: u32,
    /// Name length in bytes.
    pub name_len: u16,
    /// 1 for direct children of a root (saturating).
    pub depth: u8,
    pub flags: u8,
}

impl Entry {
    pub(crate) fn is_dir(&self) -> bool {
        self.flags & F_DIR != 0
    }
    /// A directory whose contents the index keeps track of.
    pub(crate) fn is_walked(&self) -> bool {
        self.flags & (F_DIR | F_LINK | F_CLOSED) == F_DIR
    }
    pub(crate) fn is_live(&self) -> bool {
        self.flags & F_DELETED == 0
    }
    /// Size in bytes; `None` where it means nothing, for directories and packages.
    pub(crate) fn known_size(&self) -> Option<u64> {
        (self.flags & (F_DIR | F_PACKAGE) == 0).then_some(self.size)
    }
}

/// A resolved path: a root itself or an indexed entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Root(usize),
    Entry(u32),
}

impl Node {
    pub(crate) fn as_parent(self) -> u32 {
        match self {
            Node::Root(r) => ROOT_BIT | r as u32,
            Node::Entry(i) => i,
        }
    }
}

/// `u64` keys are already well-mixed hashes; don't hash them again.
#[derive(Default, Clone, Copy)]
pub(crate) struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

type Lookup = HashMap<u64, u32, BuildHasherDefault<IdHasher>>;

pub(crate) struct Store {
    roots: Vec<PathBuf>,
    names: String,
    entries: Vec<Entry>,
    lookup: Lookup,
    live: usize,
    dead_name_bytes: usize,
    needs_sweep: bool,
}

impl Store {
    pub(crate) fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            names: String::new(),
            entries: Vec::new(),
            lookup: Lookup::default(),
            live: 0,
            dead_name_bytes: 0,
            needs_sweep: false,
        }
    }

    /// Rebuilds a store from persisted parts. Returns `None` if they are inconsistent.
    pub(crate) fn from_parts(roots: Vec<PathBuf>, names: String, entries: Vec<Entry>) -> Option<Self> {
        let mut s = Self::new(roots);
        s.lookup.reserve(entries.len());
        for (i, e) in entries.iter().enumerate() {
            let end = e.name_off as usize + e.name_len as usize;
            if end > names.len() || !names.is_char_boundary(e.name_off as usize) || !names.is_char_boundary(end) {
                return None;
            }
            if e.parent & ROOT_BIT != 0 {
                if (e.parent & !ROOT_BIT) as usize >= s.roots.len() {
                    return None;
                }
            } else if e.parent as usize >= i || !entries[e.parent as usize].is_dir() {
                return None;
            }
        }
        s.names = names;
        s.entries = entries;
        for i in 0..s.entries.len() {
            let e = s.entries[i];
            if e.is_live() {
                s.live += 1;
                s.lookup.entry(key(e.parent, s.name(&e))).or_insert(i as u32);
            } else {
                s.dead_name_bytes += e.name_len as usize;
            }
        }
        Some(s)
    }

    pub(crate) fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn names(&self) -> &str {
        &self.names
    }

    /// Number of live (searchable) entries.
    pub(crate) fn live(&self) -> usize {
        self.live
    }

    /// Fraction of records that are tombstones.
    pub(crate) fn dead_ratio(&self) -> f32 {
        if self.entries.is_empty() { 0.0 } else { 1.0 - self.live as f32 / self.entries.len() as f32 }
    }

    pub(crate) fn name(&self, e: &Entry) -> &str {
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    #[cfg(test)]
    pub(crate) fn name_of(&self, idx: u32) -> &str {
        self.name(&self.entries[idx as usize])
    }

    pub(crate) fn entry(&self, idx: u32) -> &Entry {
        &self.entries[idx as usize]
    }

    /// Live child `name` (as the file system compares names) of `parent`.
    pub(crate) fn find_child(&self, parent: u32, name: &str) -> Option<u32> {
        let idx = *self.lookup.get(&key(parent, name))?;
        let e = &self.entries[idx as usize];
        (e.is_live() && e.parent == parent && same_name(self.name(e), name)).then_some(idx)
    }

    /// Which root `path` is under, and its components relative to that root.
    pub(crate) fn locate<'a>(&self, path: &'a Path) -> Option<(usize, Vec<&'a str>)> {
        locate_in(&self.roots, path)
    }

    /// Resolves an absolute path to a root or a live entry.
    pub(crate) fn find_path(&self, path: &Path) -> Option<Node> {
        let (root, comps) = self.locate(path)?;
        let mut node = Node::Root(root);
        for c in comps {
            node = Node::Entry(self.find_child(node.as_parent(), c)?);
        }
        Some(node)
    }

    /// Inserts `name` under `parent`, or updates the existing entry of that name.
    /// Returns the entry index and whether anything changed.
    pub(crate) fn upsert(&mut self, parent: u32, name: &str, meta: &Meta, depth: u8) -> (u32, bool) {
        debug_assert!(!name.is_empty() && name.len() <= u16::MAX as usize);
        let flags = flags_for(name, meta);
        let k = key(parent, name);
        if let Some(&idx) = self.lookup.get(&k) {
            let e = self.entries[idx as usize];
            if e.is_live() && e.parent == parent && same_name(self.name(&e), name) {
                if (e.flags & F_DIR) == (flags & F_DIR) {
                    let mut changed = false;
                    let slot = &mut self.entries[idx as usize];
                    if slot.size != meta.size || slot.mtime != meta.mtime || slot.flags != flags {
                        slot.size = meta.size;
                        slot.mtime = meta.mtime;
                        slot.flags = flags;
                        changed = true;
                    }
                    if self.name(&e) != name {
                        // Case-only rename (or accents in another encoding, so the length may
                        // change): point at a fresh copy of the name.
                        self.dead_name_bytes += e.name_len as usize;
                        let off = self.push_name(name);
                        let slot = &mut self.entries[idx as usize];
                        slot.name_off = off;
                        slot.name_len = name.len() as u16;
                        changed = true;
                    }
                    return (idx, changed);
                }
                // File became a directory or vice versa: replace the record.
                self.remove(idx);
            }
        }
        let idx = self.entries.len() as u32;
        let name_off = self.push_name(name);
        self.entries.push(Entry {
            name_off,
            parent,
            size: meta.size,
            mtime: meta.mtime,
            name_len: name.len() as u16,
            depth,
            flags,
        });
        self.live += 1;
        // On a (practically impossible) 64-bit collision the older entry keeps the slot;
        // the new one is still searchable, just not addressable by path until a rescan.
        self.lookup.entry(k).or_insert(idx);
        (idx, true)
    }

    /// Inserts or updates the entry at absolute `path`; its parent must already exist.
    pub(crate) fn upsert_path(&mut self, path: &Path, meta: &Meta) -> bool {
        let Some((root, comps)) = self.locate(path) else { return false };
        let Some((name, dirs)) = comps.split_last() else { return false };
        let mut parent = ROOT_BIT | root as u32;
        for d in dirs {
            match self.find_child(parent, d) {
                Some(i) if self.entries[i as usize].is_dir() => parent = i,
                _ => return false,
            }
        }
        let depth = comps.len().min(u8::MAX as usize) as u8;
        self.upsert(parent, name, meta, depth).1
    }

    fn push_name(&mut self, name: &str) -> u32 {
        let off = self.names.len();
        assert!(off + name.len() < u32::MAX as usize, "name arena overflow");
        self.names.push_str(name);
        off as u32
    }

    /// Marks an entry deleted. Descendants of a removed directory are dropped by
    /// [`Store::sweep`]. Returns false if it was already deleted.
    pub(crate) fn remove(&mut self, idx: u32) -> bool {
        let e = self.entries[idx as usize];
        if !e.is_live() {
            return false;
        }
        self.entries[idx as usize].flags |= F_DELETED;
        let k = key(e.parent, self.name(&e));
        if self.lookup.get(&k) == Some(&idx) {
            self.lookup.remove(&k);
        }
        self.live -= 1;
        self.dead_name_bytes += e.name_len as usize;
        if e.is_dir() {
            self.needs_sweep = true;
        }
        true
    }

    /// Removes the entry at `path` (and, after [`Store::sweep`], its subtree).
    pub(crate) fn remove_path(&mut self, path: &Path) -> bool {
        match self.find_path(path) {
            Some(Node::Entry(i)) => self.remove(i),
            _ => false,
        }
    }

    /// Deletes every live entry whose ancestor is deleted. One forward pass, thanks to
    /// the parent-before-child invariant.
    pub(crate) fn sweep(&mut self) {
        if !std::mem::take(&mut self.needs_sweep) {
            return;
        }
        for i in 0..self.entries.len() {
            let e = self.entries[i];
            if e.is_live() && e.parent & ROOT_BIT == 0 && !self.entries[e.parent as usize].is_live() {
                self.remove(i as u32);
            }
        }
        self.needs_sweep = false;
    }

    /// Absolute path of an entry.
    pub(crate) fn full_path(&self, idx: u32) -> PathBuf {
        let mut chain = Vec::new();
        let mut cur = idx;
        loop {
            let e = &self.entries[cur as usize];
            chain.push(self.name(e));
            if e.parent & ROOT_BIT != 0 {
                let mut p = self.roots[(e.parent & !ROOT_BIT) as usize].clone();
                for n in chain.iter().rev() {
                    p.push(n);
                }
                return p;
            }
            cur = e.parent;
        }
    }

    /// A copy without tombstones and with a tight name arena.
    pub(crate) fn compacted(&self) -> Store {
        let mut out = Store::new(self.roots.clone());
        out.entries.reserve_exact(self.live);
        out.names.reserve_exact(self.names.len() - self.dead_name_bytes.min(self.names.len()));
        out.lookup.reserve(self.live);
        let mut remap = vec![u32::MAX; self.entries.len()];
        for (i, e) in self.entries.iter().enumerate() {
            if !e.is_live() {
                continue;
            }
            let parent = if e.parent & ROOT_BIT != 0 {
                e.parent
            } else {
                match remap[e.parent as usize] {
                    u32::MAX => continue, // orphan (unswept); drop it
                    p => p,
                }
            };
            let name = self.name(e);
            let idx = out.entries.len() as u32;
            let name_off = out.push_name(name);
            out.entries.push(Entry { name_off, parent, ..*e });
            out.lookup.entry(key(parent, name)).or_insert(idx);
            out.live += 1;
            remap[i] = idx;
        }
        out
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
        self.names.shrink_to_fit();
        self.lookup.shrink_to_fit();
    }

    /// Approximate heap footprint in bytes.
    pub(crate) fn heap_bytes(&self) -> usize {
        // hashbrown: one (u64, u32) slot (16 bytes with padding) + 1 control byte per bucket;
        // buckets ≈ capacity * 8/7.
        let buckets = self.lookup.capacity() * 8 / 7;
        self.entries.capacity() * std::mem::size_of::<Entry>()
            + self.names.capacity()
            + buckets * (std::mem::size_of::<(u64, u32)>() + 1)
            + self.roots.iter().map(|r| r.as_os_str().len()).sum::<usize>()
    }
}

fn flags_for(name: &str, meta: &Meta) -> u8 {
    let mut f = 0;
    if meta.dir {
        f |= F_DIR;
    }
    if name.is_ascii() {
        f |= F_ASCII;
    } else if !is_composed(name) {
        f |= F_DECOMPOSED;
    }
    if meta.cloud {
        f |= F_CLOUD;
    }
    if meta.link {
        f |= F_LINK;
    }
    if meta.closed {
        f |= F_CLOSED;
    }
    if meta.package {
        f |= F_PACKAGE;
    }
    f
}

/// Hash of `(parent, name)`, the same for names the file system considers equal.
pub(crate) fn key(parent: u32, name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (parent as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    feed_key(name, |b| h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
    // splitmix64 finaliser: hashbrown uses both the low and the top bits.
    let mut z = h;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Components of `path` below `root` (names compared like the file system does it), or `None` if it is
/// not under it.
pub(crate) fn rel_components<'a>(root: &Path, path: &'a Path) -> Option<Vec<&'a str>> {
    let mut pc = path.components();
    for rc in root.components() {
        let p = pc.next()?;
        let same = match (rc, p) {
            (Component::Prefix(a), Component::Prefix(b)) => {
                same_name(&a.as_os_str().to_string_lossy(), &b.as_os_str().to_string_lossy())
            }
            (Component::RootDir, Component::RootDir) => true,
            (Component::Normal(a), Component::Normal(b)) => {
                same_name(&a.to_string_lossy(), &b.to_string_lossy())
            }
            (a, b) => a == b,
        };
        if !same {
            return None;
        }
    }
    pc.map(|c| match c {
        Component::Normal(s) => s.to_str(),
        _ => None,
    })
    .collect()
}

/// The (deepest) root containing `path`, and the path's components below it.
pub(crate) fn locate_in<'a>(roots: &[PathBuf], path: &'a Path) -> Option<(usize, Vec<&'a str>)> {
    roots
        .iter()
        .enumerate()
        .filter_map(|(i, r)| rel_components(r, path).map(|c| (i, c)))
        .min_by_key(|(_, c)| c.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::abs;

    pub(crate) fn file(size: u64, mtime: u32) -> Meta {
        Meta { size, mtime, ..Meta::default() }
    }
    pub(crate) fn dir() -> Meta {
        Meta { dir: true, ..Meta::default() }
    }

    /// Builds a store from paths relative to `abs(root)`; a trailing `/` makes a directory.
    /// Missing parent directories are created.
    pub(crate) fn store_from(root: &str, paths: &[&str]) -> Store {
        let mut s = Store::new(vec![abs(root)]);
        for p in paths {
            let is_dir = p.ends_with('/');
            let parts: Vec<&str> = p.trim_end_matches('/').split('/').collect();
            let mut parent = ROOT_BIT;
            for (i, part) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let meta = if last && !is_dir { file(100, 1_700_000_000) } else { dir() };
                parent = s.upsert(parent, part, &meta, (i + 1) as u8).0;
            }
        }
        s
    }

    #[test]
    fn entry_is_24_bytes() {
        assert_eq!(std::mem::size_of::<Entry>(), 24);
    }

    #[test]
    fn insert_find_and_case_insensitive_lookup() {
        let s = store_from("root", &["Docs/Work/Report.PDF", "Docs/Notes.md", "music/"]);
        assert_eq!(s.live(), 5);
        let p = s.find_path(&abs("ROOT/docs/work/report.pdf")).unwrap();
        let Node::Entry(i) = p else { panic!() };
        assert_eq!(s.name_of(i), "Report.PDF");
        assert_eq!(s.full_path(i), abs("root/Docs/Work/Report.PDF"));
        assert_eq!(s.entry(i).depth, 3);
        assert_eq!(s.find_path(&abs("root")), Some(Node::Root(0)));
        assert_eq!(s.find_path(&abs("other/Docs")), None);
        assert_eq!(s.find_path(&abs("root/Docs/nope")), None);
    }

    #[test]
    fn upsert_updates_in_place_and_handles_case_renames() {
        let mut s = store_from("r", &["a/b.txt"]);
        let (i, changed) = s.upsert(0, "b.txt", &file(100, 1_700_000_000), 2);
        assert!(!changed);
        let (j, changed) = s.upsert(0, "b.txt", &file(5, 1_800_000_000), 2);
        assert!(changed && i == j);
        assert_eq!(s.entry(j).size, 5);
        let (k, changed) = s.upsert(0, "B.TXT", &file(5, 1_800_000_000), 2);
        assert!(changed && k == j);
        assert_eq!(s.name_of(k), "B.TXT");
        assert_eq!(s.live(), 2);
        // Type change replaces the record.
        let (d, _) = s.upsert(0, "b.txt", &dir(), 2);
        assert_ne!(d, j);
        assert!(s.entry(d).is_dir());
        assert_eq!(s.live(), 2);
    }

    #[test]
    #[cfg(windows)]
    fn drive_letters_ignore_case() {
        let s = store_from("root", &["a.txt"]);
        assert!(s.find_path(Path::new(r"c:\ROOT\A.TXT")).is_some());
        assert!(s.find_path(Path::new(r"D:\root\a.txt")).is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn accents_are_found_in_both_encodings_and_renamed() {
        let (composed, decomposed) = ("Caf\u{e9}.txt", "Cafe\u{301}.txt");
        let mut s = store_from("r", &[&format!("a/{composed}")]);
        let Some(Node::Entry(i)) = s.find_path(&abs("r/a").join(decomposed)) else { panic!() };
        assert_eq!(s.full_path(i), abs("r/a").join(composed));
        assert_eq!(s.entry(i).flags & F_DECOMPOSED, 0);
        // The other encoding is longer.
        let (j, changed) = s.upsert(0, decomposed, &file(100, 1_700_000_000), 2);
        assert!(changed && i == j);
        assert_eq!(s.name_of(j), decomposed);
        assert_ne!(s.entry(j).flags & F_DECOMPOSED, 0);
        assert_eq!(s.live(), 2);
        assert!(s.remove_path(&abs("R/A").join(composed.to_uppercase())));
    }

    #[test]
    fn closed_folders_and_packages() {
        let mut s = Store::new(vec![abs("r")]);
        let mut add = |name: &str, meta: Meta| {
            let i = s.upsert(ROOT_BIT, name, &meta, 1).0;
            (s.entry(i).is_dir(), s.entry(i).is_walked(), s.entry(i).known_size())
        };
        assert_eq!(add("dir", dir()), (true, true, None));
        assert_eq!(add("closed", Meta { closed: true, ..dir() }), (true, false, None));
        assert_eq!(add("link", Meta { link: true, ..dir() }), (true, false, None));
        assert_eq!(add("app", Meta { package: true, ..Meta::default() }), (false, false, None));
        assert_eq!(add("file", file(5, 1)), (false, false, Some(5)));
    }

    #[test]
    fn removing_a_directory_sweeps_its_subtree() {
        let mut s = store_from("r", &["a/b/c/d.txt", "a/b/e.txt", "a/f.txt", "g.txt"]);
        assert_eq!(s.live(), 7);
        assert!(s.remove_path(&abs("r/a/b")));
        s.sweep();
        assert_eq!(s.live(), 3, "a, a/f.txt, g.txt remain");
        assert!(s.find_path(&abs("r/a/b/c/d.txt")).is_none());
        assert!(s.find_path(&abs("r/a/f.txt")).is_some());
        assert!(!s.remove_path(&abs("r/a/b")));
        let c = s.compacted();
        assert_eq!(c.live(), 3);
        assert_eq!(c.entries().len(), 3);
        assert!(c.find_path(&abs("r/a/f.txt")).is_some());
        assert!(c.names().len() < s.names().len());
    }

    #[test]
    fn upsert_path_requires_existing_parent() {
        let mut s = store_from("r", &["a/"]);
        assert!(s.upsert_path(&abs("r/a/x.txt"), &file(1, 1)));
        assert!(!s.upsert_path(&abs("r/missing/x.txt"), &file(1, 1)));
        assert!(!s.upsert_path(&abs("elsewhere/x.txt"), &file(1, 1)));
        assert_eq!(s.live(), 2);
    }

    #[test]
    fn from_parts_validates() {
        let s = store_from("r", &["a/b.txt", "c/"]);
        let ok = Store::from_parts(s.roots().to_vec(), s.names().to_string(), s.entries().to_vec()).unwrap();
        assert_eq!(ok.live(), 3);
        assert!(ok.find_path(&abs("r/a/b.txt")).is_some());
        let mut bad = s.entries().to_vec();
        bad[0].parent = 2; // parent after child
        assert!(Store::from_parts(s.roots().to_vec(), s.names().to_string(), bad).is_none());
        let mut bad = s.entries().to_vec();
        bad[1].name_len = 200;
        assert!(Store::from_parts(s.roots().to_vec(), s.names().to_string(), bad).is_none());
    }

    #[test]
    fn locate_prefers_deepest_root() {
        let roots = vec![abs("a"), abs("a/b")];
        let path = abs("A/B/c/d");
        let (r, comps) = locate_in(&roots, &path).unwrap();
        assert_eq!((r, comps), (1, vec!["c", "d"]));
        assert!(locate_in(&roots, &abs("ab/c")).is_none());
    }

    #[test]
    fn memory_per_entry_is_compact() {
        // 100k entries with realistic name lengths (~18 bytes).
        let mut s = Store::new(vec![abs("r")]);
        let mut dirs = vec![ROOT_BIT];
        for i in 0..100_000u32 {
            let parent = dirs[(i as usize * 7919) % dirs.len()];
            let depth = if parent & ROOT_BIT != 0 { 1 } else { s.entry(parent).depth + 1 };
            if i % 10 == 0 {
                let (d, _) = s.upsert(parent, &format!("Folder name {i}"), &dir(), depth);
                dirs.push(d);
            } else {
                s.upsert(parent, &format!("document_{i}.pdf"), &file(i as u64, 1_700_000_000), depth);
            }
        }
        s.shrink_to_fit();
        let per = s.heap_bytes() / s.live();
        assert!(per < 120, "{per} bytes/entry");
    }
}
