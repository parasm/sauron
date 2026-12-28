//! Where the history keeps what doesn't fit into the index: on disk, or in memory for as long as
//! there is no key to write files with.

use std::collections::HashMap;
use std::io;
use std::sync::{Mutex, MutexGuard};

use crate::persist::{BlobKind, Disk};
use crate::{Error, Result};

/// What [`Memory`] holds at most. A session without a key must not grow without limit; the
/// oldest entries make room for new ones.
const MEMORY_MAX_BYTES: usize = 256 * 1024 * 1024;

/// The current home of the blobs.
pub(crate) enum Storage {
    /// Nothing outlives the session.
    Memory(Memory),
    /// Encrypted files.
    Disk(Disk),
}

impl Storage {
    pub fn memory() -> Self {
        Storage::Memory(Memory::new(MEMORY_MAX_BYTES))
    }

    pub fn disk(&self) -> Option<&Disk> {
        match self {
            Storage::Memory(_) => None,
            Storage::Disk(disk) => Some(disk),
        }
    }

    /// Whether something has to be deleted before `bytes` more can be written. Never the case for
    /// what wouldn't fit even then.
    pub fn is_full_for(&self, bytes: usize) -> bool {
        match self {
            Storage::Memory(memory) => bytes <= memory.max_bytes && !memory.has_room(bytes),
            Storage::Disk(_) => false,
        }
    }

    pub fn write_blob(&self, id: u64, kind: BlobKind, plain: &[u8]) -> Result<()> {
        match self {
            Storage::Memory(memory) => memory.write(id, kind, plain),
            Storage::Disk(disk) => disk.write_blob(id, kind, plain),
        }
    }

    pub fn read_blob(&self, id: u64, kind: BlobKind) -> Result<Vec<u8>> {
        match self {
            Storage::Memory(memory) => memory.read(id, kind),
            Storage::Disk(disk) => disk.read_blob(id, kind),
        }
    }

    pub fn delete_blobs(&self, id: u64) {
        match self {
            Storage::Memory(memory) => memory.delete(id),
            Storage::Disk(disk) => disk.delete_blobs(id),
        }
    }
}

/// Blobs in memory, up to a limit.
pub(crate) struct Memory {
    blobs: Mutex<HashMap<(u64, BlobKind), Vec<u8>>>,
    max_bytes: usize,
}

impl Memory {
    fn new(max_bytes: usize) -> Self {
        Self { blobs: Mutex::default(), max_bytes }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<(u64, BlobKind), Vec<u8>>> {
        self.blobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn has_room(&self, bytes: usize) -> bool {
        self.lock().values().map(Vec::len).sum::<usize>().saturating_add(bytes) <= self.max_bytes
    }

    fn write(&self, id: u64, kind: BlobKind, plain: &[u8]) -> Result<()> {
        if !self.has_room(plain.len()) {
            return Err(Error::Io(io::Error::new(io::ErrorKind::OutOfMemory, "too large to keep in memory")));
        }
        self.lock().insert((id, kind), plain.to_vec());
        Ok(())
    }

    fn read(&self, id: u64, kind: BlobKind) -> Result<Vec<u8>> {
        self.lock().get(&(id, kind)).cloned().ok_or_else(|| Error::Io(io::ErrorKind::NotFound.into()))
    }

    fn delete(&self, id: u64) {
        self.lock().retain(|(blob, _), _| *blob != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keeps_and_forgets() {
        let storage = Storage::memory();
        assert!(storage.disk().is_none());
        storage.write_blob(1, BlobKind::Image, b"image").unwrap();
        storage.write_blob(1, BlobKind::Thumb, b"thumb").unwrap();
        storage.write_blob(2, BlobKind::Payload, b"payload").unwrap();
        assert_eq!(storage.read_blob(1, BlobKind::Image).unwrap(), b"image");
        assert!(matches!(storage.read_blob(1, BlobKind::Payload), Err(Error::Io(_))));
        storage.delete_blobs(1);
        assert!(storage.read_blob(1, BlobKind::Image).is_err());
        assert!(storage.read_blob(1, BlobKind::Thumb).is_err());
        assert_eq!(storage.read_blob(2, BlobKind::Payload).unwrap(), b"payload");
    }

    #[test]
    fn memory_is_limited() {
        let memory = Memory::new(10);
        memory.write(1, BlobKind::Payload, &[0; 6]).unwrap();
        assert!(memory.has_room(4) && !memory.has_room(5) && !memory.has_room(usize::MAX));
        assert!(memory.write(2, BlobKind::Payload, &[0; 5]).is_err());
        assert!(memory.read(2, BlobKind::Payload).is_err());
        let storage = Storage::Memory(memory);
        assert!(!storage.is_full_for(4) && storage.is_full_for(5) && storage.is_full_for(10));
        assert!(!storage.is_full_for(11), "deleting wouldn't help");
        storage.delete_blobs(1);
        storage.write_blob(2, BlobKind::Payload, &[0; 10]).unwrap();
    }
}
