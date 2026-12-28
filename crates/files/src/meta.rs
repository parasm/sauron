//! What the index keeps about a file, independent of the operating system. `win::fs` and
//! `mac::fs` fill it in, always without opening the file.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The metadata the index keeps per entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    /// A folder. macOS packages (`.app`, `.photoslibrary`) don't count: like the Finder, the index
    /// shows them as files.
    pub dir: bool,
    /// File size in bytes (0 for directories and packages).
    pub size: u64,
    /// Last write time, seconds since the Unix epoch (0 = unknown).
    pub mtime: u32,
    /// Symlink or junction (name-surrogate reparse point): never descended into.
    pub link: bool,
    /// The data (or, for a folder, the listing) lives in the cloud and reading it would fetch it.
    pub cloud: bool,
    /// A folder that must not be opened: its listing would have to be fetched from the cloud, or
    /// (macOS) the user would be asked for permission.
    pub closed: bool,
    /// A macOS package: a folder that is one document or app for the user.
    pub package: bool,
}

impl Meta {
    /// Whether a walker may enumerate this directory.
    pub(crate) fn descendable(&self) -> bool {
        self.dir && !self.link && !self.closed
    }
}

/// Seconds since the Unix epoch, saturating to `0..=u32::MAX` (0 doubles as "unknown").
pub(crate) fn unix_secs(t: SystemTime) -> u32 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs().min(u32::MAX as u64) as u32).unwrap_or(0)
}

/// Inverse of [`unix_secs`]; 0 maps to `None`.
pub(crate) fn from_unix_secs(s: u32) -> Option<SystemTime> {
    (s != 0).then(|| UNIX_EPOCH + Duration::from_secs(s as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_seconds_round_trip() {
        let unix = 1_577_836_800;
        assert_eq!(from_unix_secs(0), None);
        assert_eq!(unix_secs(from_unix_secs(unix).unwrap()), unix);
        assert_eq!(unix_secs(UNIX_EPOCH - Duration::from_secs(5)), 0);
        assert_eq!(unix_secs(UNIX_EPOCH + Duration::from_secs(1 << 40)), u32::MAX);
    }

    #[test]
    fn only_plain_open_folders_are_entered() {
        let dir = Meta { dir: true, ..Meta::default() };
        assert!(dir.descendable());
        assert!(!Meta { link: true, ..dir }.descendable());
        assert!(!Meta { closed: true, ..dir }.descendable());
        assert!(!Meta::default().descendable());
        assert!(!Meta { package: true, ..Meta::default() }.descendable());
    }
}
