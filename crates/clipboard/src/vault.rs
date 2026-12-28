//! What the storage needs from the operating system to encrypt its files. The implementations
//! are `win::dpapi` (DPAPI) and `mac::vault` (AES-256-GCM with a key from the Keychain).

use crate::Result;

/// Encrypts and decrypts the files in `data_dir`.
pub(crate) trait Vault: Send + Sync {
    /// Encrypts `plain` into the contents of a file. `name` is the file's name, for vaults that
    /// tie the contents to it.
    fn seal(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>>;

    /// Decrypts the contents of the file `name`. Fails on damage, tampering and a different key.
    fn unseal(&self, name: &str, sealed: &[u8]) -> Result<Vec<u8>>;
}

/// Where the key comes from.
pub(crate) trait KeySource: Send + Sync {
    /// Whether [`open`](Self::open) returns at once, without asking the user anything.
    fn is_instant(&self) -> bool;

    /// Fetches the key, making one the first time. May wait for the user unless
    /// [`is_instant`](Self::is_instant), and is called at most once per history.
    fn open(&self) -> Result<Box<dyn Vault>>;
}
