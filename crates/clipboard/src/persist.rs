//! On-disk layout in `data_dir`, everything DPAPI-encrypted:
//!
//! - `history.idx`: the index (JSON list of records, newest first);
//! - `blobs/<id>.dat`: full text + HTML/RTF for long or rich text entries;
//! - `blobs/<id>.png` / `blobs/<id>.thm`: image and thumbnail (PNG).
//!
//! Every file is `MAGIC || CryptProtectData(plain)`, written to `<name>.tmp` and renamed over.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::Record;
use crate::{Error, dpapi};

const INDEX_VERSION: u32 = 1;
const FILE_MAGIC: &[u8; 4] = b"SCH1";
const PAYLOAD_MAGIC: &[u8; 4] = b"SCP1";
const INDEX_FILE: &str = "history.idx";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlobKind {
    Payload,
    Image,
    Thumb,
}

impl BlobKind {
    fn ext(self) -> &'static str {
        match self {
            BlobKind::Payload => "dat",
            BlobKind::Image => "png",
            BlobKind::Thumb => "thm",
        }
    }
}

#[derive(Serialize)]
struct IndexOut<'a> {
    version: u32,
    next_id: u64,
    entries: Vec<&'a Record>,
}

#[derive(Deserialize)]
pub(crate) struct IndexIn {
    version: u32,
    pub next_id: u64,
    pub entries: Vec<Record>,
}

pub(crate) struct Disk {
    dir: PathBuf,
    blobs: PathBuf,
}

impl Disk {
    pub fn new(dir: &Path) -> std::io::Result<Self> {
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs)?;
        Ok(Self { dir: dir.to_path_buf(), blobs })
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    fn blob_path(&self, id: u64, kind: BlobKind) -> PathBuf {
        self.blobs.join(format!("{id}.{}", kind.ext()))
    }

    /// Serialises the index (cheap; call under the state lock, then write outside it).
    pub fn encode_index<'a>(next_id: u64, records: impl Iterator<Item = &'a Record>) -> Result<Vec<u8>, Error> {
        let out = IndexOut { version: INDEX_VERSION, next_id, entries: records.collect() };
        serde_json::to_vec(&out).map_err(|_| Error::Corrupt("index serialisation failed"))
    }

    pub fn write_index(&self, json: &[u8]) -> Result<(), Error> {
        atomic_write(&self.index_path(), &seal(json)?)?;
        Ok(())
    }

    /// `Ok(None)` when there is no index yet.
    pub fn read_index(&self) -> Result<Option<IndexIn>, Error> {
        let bytes = match fs::read(self.index_path()) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let plain = unseal(&bytes)?;
        let index: IndexIn = serde_json::from_slice(&plain).map_err(|_| Error::Corrupt("index is not valid JSON"))?;
        if index.version != INDEX_VERSION {
            return Err(Error::Corrupt("unsupported index version"));
        }
        Ok(Some(index))
    }

    /// Moves an unreadable index aside (never deletes it) so a fresh one can be started.
    pub fn quarantine_index(&self) {
        let ms = crate::store::to_ms(std::time::SystemTime::now());
        let to = self.dir.join(format!("{INDEX_FILE}.bad-{ms}"));
        if let Err(e) = fs::rename(self.index_path(), &to) {
            log::warn!("clipboard: could not move unreadable index aside: {e}");
        }
    }

    pub fn write_blob(&self, id: u64, kind: BlobKind, plain: &[u8]) -> Result<(), Error> {
        atomic_write(&self.blob_path(id, kind), &seal(plain)?)?;
        Ok(())
    }

    pub fn read_blob(&self, id: u64, kind: BlobKind) -> Result<Vec<u8>, Error> {
        unseal(&fs::read(self.blob_path(id, kind))?)
    }

    pub fn delete_blobs(&self, id: u64) {
        for kind in [BlobKind::Payload, BlobKind::Image, BlobKind::Thumb] {
            match fs::remove_file(self.blob_path(id, kind)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => log::warn!("clipboard: could not delete blob {id}.{}: {e}", kind.ext()),
            }
        }
    }

    /// Deletes blobs whose id is not in `live` and stray temp files. Returns how many were removed.
    pub fn cleanup(&self, live: &HashSet<u64>) -> usize {
        let Ok(dir) = fs::read_dir(&self.blobs) else { return 0 };
        let mut removed = 0;
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.split('.').next().and_then(|s| s.parse::<u64>().ok());
            let stale = name.ends_with(".tmp") || id.is_none_or(|id| !live.contains(&id));
            if stale && entry.file_type().is_ok_and(|t| t.is_file()) && fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        removed
    }
}

fn seal(plain: &[u8]) -> Result<Vec<u8>, Error> {
    let cipher = dpapi::protect(plain)?;
    let mut out = Vec::with_capacity(FILE_MAGIC.len() + cipher.len());
    out.extend_from_slice(FILE_MAGIC);
    out.extend_from_slice(&cipher);
    Ok(out)
}

fn unseal(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let cipher = bytes.strip_prefix(FILE_MAGIC.as_slice()).ok_or(Error::Corrupt("unknown file format"))?;
    dpapi::unprotect(cipher).map_err(|_| Error::Corrupt("decryption failed (different user or damaged file)"))
}

/// Writes `bytes` to `path` via a flushed temp file + rename, so readers never see a partial file.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        // std::fs::rename replaces an existing target on Windows (MoveFileExW + REPLACE_EXISTING).
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Full content of a text entry: the text plus optional raw `HTML Format` / `Rich Text Format` bytes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct Payload {
    pub text: String,
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
}

impl Payload {
    const TEXT: u8 = 1;
    const HTML: u8 = 2;
    const RTF: u8 = 3;

    /// `MAGIC` then `(tag: u8, len: u32 LE, bytes)` sections.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = PAYLOAD_MAGIC.to_vec();
        let mut section = |tag: u8, data: &[u8]| {
            out.push(tag);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        };
        section(Self::TEXT, self.text.as_bytes());
        if let Some(h) = &self.html {
            section(Self::HTML, h);
        }
        if let Some(r) = &self.rtf {
            section(Self::RTF, r);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        const BAD: Error = Error::Corrupt("bad payload");
        let mut rest = bytes.strip_prefix(PAYLOAD_MAGIC.as_slice()).ok_or(BAD)?;
        let mut out = Payload::default();
        while !rest.is_empty() {
            let (&tag, tail) = rest.split_first().ok_or(BAD)?;
            let len = u32::from_le_bytes(tail.get(..4).ok_or(BAD)?.try_into().map_err(|_| BAD)?) as usize;
            let data = tail.get(4..4 + len).ok_or(BAD)?;
            match tag {
                Self::TEXT => out.text = String::from_utf8(data.to_vec()).map_err(|_| BAD)?,
                Self::HTML => out.html = Some(data.to_vec()),
                Self::RTF => out.rtf = Some(data.to_vec()),
                _ => {} // Unknown sections from newer versions are skipped.
            }
            rest = &tail[4 + len..];
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::store::tests::text_rec;

    /// A unique, empty temp directory removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "sauron-clipboard-test-{tag}-{}-{}-{nanos}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn payload_round_trip() {
        let p = Payload { text: "synthetic ✓".into(), html: Some(b"<b>x</b>".to_vec()), rtf: None };
        assert_eq!(Payload::decode(&p.encode()).unwrap(), p);
        let p = Payload { text: String::new(), html: None, rtf: Some(vec![0, 1, 2]) };
        assert_eq!(Payload::decode(&p.encode()).unwrap(), p);
    }

    #[test]
    fn payload_rejects_corruption() {
        let enc = Payload { text: "abc".into(), ..Default::default() }.encode();
        assert!(Payload::decode(&enc[..enc.len() - 1]).is_err());
        assert!(Payload::decode(b"XXXX").is_err());
        let mut bad_utf8 = PAYLOAD_MAGIC.to_vec();
        bad_utf8.extend_from_slice(&[1, 1, 0, 0, 0, 0xFF]);
        assert!(Payload::decode(&bad_utf8).is_err());
    }

    #[test]
    fn index_round_trip_is_encrypted() {
        let tmp = TempDir::new("index");
        let disk = Disk::new(&tmp.0).unwrap();
        assert!(disk.read_index().unwrap().is_none());
        let mut a = text_rec(1, "synthetic-marker-alpha", 10);
        a.pinned = true;
        a.title = Some("Renamed".into());
        let b = text_rec(2, "synthetic-marker-beta", 20);
        let json = Disk::encode_index(3, [&b, &a].into_iter()).unwrap();
        disk.write_index(&json).unwrap();

        let raw = fs::read(tmp.0.join(INDEX_FILE)).unwrap();
        assert!(raw.starts_with(FILE_MAGIC));
        assert!(!contains(&raw, b"synthetic-marker"));
        assert!(!tmp.0.join("history.idx.tmp").exists());

        let back = disk.read_index().unwrap().unwrap();
        assert_eq!(back.next_id, 3);
        assert_eq!(back.entries, vec![b, a]);
    }

    #[test]
    fn corrupt_index_is_an_error_and_can_be_quarantined() {
        let tmp = TempDir::new("corrupt");
        let disk = Disk::new(&tmp.0).unwrap();
        fs::write(tmp.0.join(INDEX_FILE), b"SCH1garbage").unwrap();
        assert!(matches!(disk.read_index(), Err(Error::Corrupt(_))));
        disk.quarantine_index();
        assert!(disk.read_index().unwrap().is_none());
        let moved = fs::read_dir(&tmp.0).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains(".bad-"));
        assert!(moved);
    }

    #[test]
    fn blobs_round_trip_and_cleanup() {
        let tmp = TempDir::new("blobs");
        let disk = Disk::new(&tmp.0).unwrap();
        disk.write_blob(5, BlobKind::Image, b"synthetic image bytes").unwrap();
        disk.write_blob(5, BlobKind::Thumb, b"thumb").unwrap();
        disk.write_blob(6, BlobKind::Payload, b"payload").unwrap();
        assert_eq!(disk.read_blob(5, BlobKind::Image).unwrap(), b"synthetic image bytes");
        assert!(!contains(&fs::read(tmp.0.join("blobs").join("5.png")).unwrap(), b"synthetic"));
        assert!(disk.read_blob(7, BlobKind::Image).is_err());

        fs::write(tmp.0.join("blobs").join("9.png.tmp"), b"partial").unwrap();
        fs::write(tmp.0.join("blobs").join("junk.txt"), b"?").unwrap();
        let live: HashSet<u64> = [5].into_iter().collect();
        assert_eq!(disk.cleanup(&live), 3);
        assert!(disk.read_blob(5, BlobKind::Thumb).is_ok());
        assert!(disk.read_blob(6, BlobKind::Payload).is_err());

        disk.delete_blobs(5);
        disk.delete_blobs(5); // idempotent
        assert!(disk.read_blob(5, BlobKind::Image).is_err());
    }

    #[test]
    fn atomic_write_replaces() {
        let tmp = TempDir::new("atomic");
        let p = tmp.0.join("f.bin");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }
}
