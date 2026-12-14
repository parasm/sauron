//! On-disk index cache: a flat little-endian dump of the store, validated by a config
//! fingerprint and an FNV checksum. Loaded at startup so search works before the first
//! scan finishes; refreshed after every full scan.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Fnv;
use crate::store::{Entry, Store};

const MAGIC: &[u8; 4] = b"SFIX";
const VERSION: u32 = 1;
pub(crate) const FILE_NAME: &str = "files-index.bin";
/// Refuse to load caches with implausible sizes (corruption guard).
const MAX_ENTRIES: u64 = 50_000_000;

/// Serialises `store` (which should be compacted) into a byte buffer.
pub(crate) fn encode(store: &Store, fingerprint: u64, saved_at: SystemTime) -> Vec<u8> {
    let entries = store.entries();
    let names = store.names();
    let mut out = Vec::with_capacity(64 + names.len() + std::mem::size_of_val(entries));
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&fingerprint.to_le_bytes());
    out.extend_from_slice(&saved_at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&(store.roots().len() as u32).to_le_bytes());
    for r in store.roots() {
        let s = r.to_string_lossy();
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(&(names.len() as u64).to_le_bytes());
    out.extend_from_slice(names.as_bytes());
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.name_off.to_le_bytes());
        out.extend_from_slice(&e.parent.to_le_bytes());
        out.extend_from_slice(&e.size.to_le_bytes());
        out.extend_from_slice(&e.mtime.to_le_bytes());
        out.extend_from_slice(&e.name_len.to_le_bytes());
        out.push(e.depth);
        out.push(e.flags);
    }
    let mut h = Fnv::new();
    h.write(&out);
    out.extend_from_slice(&h.finish().to_le_bytes());
    out
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }
}

/// Parses a buffer produced by [`encode`]. `None` on any mismatch or corruption.
pub(crate) fn decode(buf: &[u8], fingerprint: u64) -> Option<(Store, SystemTime)> {
    if buf.len() < MAGIC.len() + 4 + 8 + 8 + 4 + 8 + 8 + 8 {
        return None;
    }
    let (body, sum) = buf.split_at(buf.len() - 8);
    let mut h = Fnv::new();
    h.write(body);
    if h.finish() != u64::from_le_bytes(sum.try_into().unwrap()) {
        return None;
    }
    let mut c = Cursor { buf: body, pos: 0 };
    if c.take(4)? != MAGIC || c.u32()? != VERSION || c.u64()? != fingerprint {
        return None;
    }
    let saved_at = UNIX_EPOCH + Duration::from_secs(c.u64()?);
    let nroots = c.u32()? as usize;
    if nroots > 256 {
        return None;
    }
    let mut roots = Vec::with_capacity(nroots);
    for _ in 0..nroots {
        let len = c.u32()? as usize;
        roots.push(PathBuf::from(std::str::from_utf8(c.take(len)?).ok()?));
    }
    let names_len = c.u64()?;
    if names_len > body.len() as u64 {
        return None;
    }
    let names = std::str::from_utf8(c.take(names_len as usize)?).ok()?.to_string();
    let count = c.u64()?;
    if count > MAX_ENTRIES || count.checked_mul(24)? > (body.len() - c.pos) as u64 {
        return None;
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        entries.push(Entry {
            name_off: c.u32()?,
            parent: c.u32()?,
            size: c.u64()?,
            mtime: c.u32()?,
            name_len: c.u16()?,
            depth: c.u8()?,
            flags: c.u8()?,
        });
    }
    if c.pos != body.len() {
        return None;
    }
    Some((Store::from_parts(roots, names, entries)?, saved_at))
}

pub(crate) fn cache_path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// Writes `bytes` to the cache file atomically (temp file + rename).
pub(crate) fn write(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let final_path = cache_path(dir);
    let tmp = dir.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, &final_path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Loads and validates the cache in `dir`.
pub(crate) fn load(dir: &Path, fingerprint: u64) -> Option<(Store, SystemTime)> {
    let bytes = std::fs::read(cache_path(dir)).ok()?;
    decode(&bytes, fingerprint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::store_from;

    #[test]
    fn round_trip_preserves_entries_and_paths() {
        let mut s = store_from(r"C:\u", &["Documents/Work/Report.pdf", "Documents/Notes.md", "music/", "ünï/cödé.txt"]);
        s.remove_path(Path::new(r"C:\u\Documents\Notes.md"));
        let compact = s.compacted();
        let when = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let bytes = encode(&compact, 42, when);
        let (back, saved) = decode(&bytes, 42).unwrap();
        assert_eq!(saved, when);
        assert_eq!(back.live(), 6, "Documents, Work, Report.pdf, music, ünï, cödé.txt");
        assert_eq!(back.roots(), compact.roots());
        for p in [r"C:\u\Documents\Work\Report.pdf", r"C:\u\music", r"C:\u\ünï\cödé.txt"] {
            assert!(back.find_path(Path::new(p)).is_some(), "{p}");
        }
        assert!(back.find_path(Path::new(r"C:\u\Documents\Notes.md")).is_none());
        assert!(decode(&bytes, 43).is_none(), "fingerprint mismatch");
        let mut bad = bytes.clone();
        bad[40] ^= 1;
        assert!(decode(&bad, 42).is_none(), "checksum");
        assert!(decode(&bytes[..bytes.len() - 1], 42).is_none(), "truncated");
        assert!(decode(b"", 42).is_none());
    }

    #[test]
    fn write_and_load_through_the_file_system() {
        let dir = tempfile::tempdir().unwrap();
        let s = store_from(r"C:\u", &["a/b.txt"]);
        let bytes = encode(&s, 7, SystemTime::now());
        write(dir.path(), &bytes).unwrap();
        let (back, _) = load(dir.path(), 7).unwrap();
        assert_eq!(back.live(), 2);
        assert!(load(dir.path(), 8).is_none());
        // Overwrite works (rename over an existing file).
        write(dir.path(), &bytes).unwrap();
        assert!(load(dir.path(), 7).is_some());
        assert!(load(&dir.path().join("missing"), 7).is_none());
    }
}
