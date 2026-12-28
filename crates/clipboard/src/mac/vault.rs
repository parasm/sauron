//! Encryption of the history's files. macOS has nothing like DPAPI, so this is AES-256-GCM with a
//! random key that is kept in the user's login keychain.
//!
//! A file is `"SCM" version key-id nonce ciphertext tag`:
//!
//! - `version` is `'1'`; `key-id` (8 random bytes, stored with the key) tells a file made with
//!   another key from a damaged one;
//! - `nonce` is 12 fresh random bytes for every file ever written. NIST allows 2³² of them per key,
//!   which is a new file every second for 136 years;
//! - the header and the file's name are authenticated along with the content, so files can't
//!   be changed, nor swapped with one another.
//!
//! The Keychain item holds `"SCK1" key-id key`. Only the app that made it can read it without the
//! user being asked. If it can't be read, nothing on disk is touched: see [`StoredKey::open`].

use aes_gcm::aead::common::Generate;
use aes_gcm::aead::common::getrandom;
use aes_gcm::aead::consts::U12;
use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce, Tag};
use sauron_mac::keychain;
use zeroize::Zeroizing;

use crate::vault::{KeySource, Vault};
use crate::{Error, Result};

/// The start of every file, whatever its version.
const FAMILY: &[u8; 3] = b"SCM";
const FILE_MAGIC: &[u8; 4] = b"SCM1";
const KEY_MAGIC: &[u8; 4] = b"SCK1";
const ID_LEN: usize = 8;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = FILE_MAGIC.len() + ID_LEN;
const SECRET_LEN: usize = KEY_MAGIC.len() + ID_LEN + KEY_LEN;

/// All of Sauron's Keychain items have the service `Sauron`, and a path-like account.
const SERVICE: &str = "Sauron";
const ACCOUNT: &str = "Sauron/clipboard-history";

/// A place for one small secret. The Keychain, except in tests.
pub(crate) trait SecretStore: Send + Sync {
    fn get(&self) -> Result<Option<Vec<u8>>>;
    fn set(&self, secret: &[u8]) -> Result<()>;
}

/// The login keychain. Both functions may wait for the user to answer macOS' question.
pub(crate) struct Keychain;

impl SecretStore for Keychain {
    fn get(&self) -> Result<Option<Vec<u8>>> {
        Ok(keychain::get(SERVICE, ACCOUNT)?)
    }

    fn set(&self, secret: &[u8]) -> Result<()> {
        Ok(keychain::set(SERVICE, ACCOUNT, secret)?)
    }
}

/// The key in a [`SecretStore`], made when it is first needed.
pub(crate) struct StoredKey<S>(pub S);

impl<S: SecretStore> KeySource for StoredKey<S> {
    fn is_instant(&self) -> bool {
        false
    }

    /// Reads the key, or makes one if there is none yet. Every other outcome is an error, after
    /// which the caller must leave the files alone: the key may be back next time. In particular, a
    /// secret that isn't understood (from a newer Sauron, say) is never replaced.
    fn open(&self) -> Result<Box<dyn Vault>> {
        if let Some(secret) = self.0.get()? {
            return Ok(Box::new(AesVault::from_secret(&Zeroizing::new(secret))?));
        }
        let secret = new_secret()?;
        self.0.set(&secret[..])?;
        // Trust only what can be read back: files written with a key that wasn't really stored
        // would be lost with the next start.
        let stored = Zeroizing::new(self.0.get()?.ok_or(Error::Corrupt("the Keychain didn't keep the key"))?);
        log::info!("clipboard: made a new key for the history");
        Ok(Box::new(AesVault::from_secret(&stored)?))
    }
}

fn new_secret() -> Result<Zeroizing<[u8; SECRET_LEN]>> {
    let mut secret = Zeroizing::new([0; SECRET_LEN]);
    let (magic, random) = secret.split_at_mut(KEY_MAGIC.len());
    magic.copy_from_slice(KEY_MAGIC);
    getrandom::fill(random).map_err(|_| Error::Corrupt("macOS gave no random numbers"))?;
    Ok(secret)
}

/// The key, ready for use. It is wiped from memory when dropped (feature `zeroize`).
struct AesVault {
    cipher: Aes256Gcm,
    key_id: [u8; ID_LEN],
}

impl AesVault {
    fn from_secret(secret: &[u8]) -> Result<Self> {
        const BAD: Error = Error::Corrupt("the key in the Keychain is damaged or from a newer Sauron");
        let rest = secret.strip_prefix(KEY_MAGIC.as_slice()).ok_or(BAD)?;
        let (key_id, key) = rest.split_first_chunk::<ID_LEN>().ok_or(BAD)?;
        Ok(Self { cipher: Aes256Gcm::new_from_slice(key).map_err(|_| BAD)?, key_id: *key_id })
    }

    fn header(&self) -> [u8; HEADER_LEN] {
        let mut header = [0; HEADER_LEN];
        header[..FILE_MAGIC.len()].copy_from_slice(FILE_MAGIC);
        header[FILE_MAGIC.len()..].copy_from_slice(&self.key_id);
        header
    }

    /// What is authenticated besides the content. The header has a fixed length, so no two
    /// different pairs give the same bytes.
    fn associated(&self, name: &str) -> Vec<u8> {
        [&self.header(), name.as_bytes()].concat()
    }

    /// Whether `sealed` is intact as far as one can tell but needs another key, or a newer Sauron.
    fn is_foreign(&self, sealed: &[u8]) -> bool {
        sealed.len() >= HEADER_LEN && sealed.starts_with(FAMILY) && !sealed.starts_with(&self.header())
    }
}

impl Vault for AesVault {
    fn seal(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let nonce = Nonce::<U12>::try_generate().map_err(|_| Error::Corrupt("macOS gave no random numbers"))?;
        // Encrypted in place, because images are large.
        let mut out = Vec::with_capacity(HEADER_LEN + NONCE_LEN + plain.len() + TAG_LEN);
        out.extend_from_slice(&self.header());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(plain);
        let content = &mut out[HEADER_LEN + NONCE_LEN..];
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce, &self.associated(name), content.into())
            .map_err(|_| Error::Corrupt("encryption failed"))?;
        out.extend_from_slice(&tag);
        Ok(out)
    }

    fn unseal(&self, name: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        const FORMAT: Error = Error::Corrupt("unknown file format");
        const FAILED: Error = Error::Corrupt("decryption failed (damaged file)");
        if self.is_foreign(sealed) {
            return Err(Error::Corrupt("made with another key or by a newer Sauron"));
        }
        let rest = sealed.strip_prefix(self.header().as_slice()).ok_or(FORMAT)?;
        let (nonce, rest) = rest.split_first_chunk::<NONCE_LEN>().ok_or(FORMAT)?;
        let (content, tag) = rest.split_last_chunk::<TAG_LEN>().ok_or(FORMAT)?;
        let mut plain = content.to_vec();
        self.cipher
            .decrypt_inout_detached(
                &Nonce::<U12>::from(*nonce),
                &self.associated(name),
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| FAILED)?;
        Ok(plain)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    /// A secret store in memory. Tests never touch the Keychain.
    #[derive(Default)]
    pub struct Secrets {
        pub secret: Mutex<Option<Vec<u8>>>,
        /// The error of the Keychain when the user says no.
        pub denied: bool,
        /// Accepts secrets without keeping them.
        pub forgetful: bool,
        pub gets: AtomicU32,
        pub sets: AtomicU32,
    }

    impl Secrets {
        /// Always the same key, so that a history can be opened again.
        pub fn fixed() -> Self {
            Self::with(secret(b'k'))
        }

        pub fn with(secret: Vec<u8>) -> Self {
            Self { secret: Mutex::new(Some(secret)), ..Default::default() }
        }
    }

    impl SecretStore for Arc<Secrets> {
        fn get(&self) -> Result<Option<Vec<u8>>> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            if self.denied {
                return Err(sauron_mac::Error::Os(-25293, "reading from the Keychain").into());
            }
            Ok(self.secret.lock().unwrap().clone())
        }

        fn set(&self, secret: &[u8]) -> Result<()> {
            self.sets.fetch_add(1, Ordering::SeqCst);
            if !self.forgetful {
                *self.secret.lock().unwrap() = Some(secret.to_vec());
            }
            Ok(())
        }
    }

    pub fn secret(fill: u8) -> Vec<u8> {
        [KEY_MAGIC.as_slice(), &[fill; ID_LEN + KEY_LEN]].concat()
    }

    pub fn test_vault() -> Box<dyn Vault> {
        Box::new(vault(b'k'))
    }

    fn vault(fill: u8) -> AesVault {
        AesVault::from_secret(&secret(fill)).unwrap()
    }

    #[test]
    fn round_trip() {
        let v = vault(1);
        for plain in [b"".to_vec(), b"synthetic test payload \x00\x01\x02 \xff".repeat(100)] {
            let file = v.seal("history.idx", &plain).unwrap();
            assert_eq!(file.len(), plain.len() + HEADER_LEN + NONCE_LEN + TAG_LEN);
            assert!(file.starts_with(b"SCM1"));
            assert!(!file.windows(9).any(|w| w == b"synthetic"));
            assert_eq!(v.unseal("history.idx", &file).unwrap(), plain);
        }
    }

    #[test]
    fn known_answer() {
        // The key and nonce of a file fix everything else; computed with Python's `cryptography`:
        // AESGCM(b"\x01"*32).encrypt(b"\x02"*12, b"synthetic", b"SCM1" + b"\x01"*8 + b"5.png")
        const FILE: &str =
            "53434d31010101010101010102020202020202020202020274afa73d2232b594b049e2b32afc57b9d97caaf0ee07e83936";
        let file: Vec<u8> =
            (0..FILE.len()).step_by(2).map(|i| u8::from_str_radix(&FILE[i..i + 2], 16).unwrap()).collect();
        assert_eq!(vault(1).unseal("5.png", &file).unwrap(), b"synthetic");
    }

    #[test]
    fn nonces_are_never_repeated() {
        let v = vault(1);
        let mut nonces: Vec<Vec<u8>> =
            (0..1000).map(|_| v.seal("x", b"same").unwrap()[HEADER_LEN..HEADER_LEN + NONCE_LEN].to_vec()).collect();
        nonces.sort();
        nonces.dedup();
        assert_eq!(nonces.len(), 1000);
    }

    #[test]
    fn every_byte_is_authenticated() {
        let v = vault(1);
        let file = v.seal("5.png", b"synthetic").unwrap();
        for i in 0..file.len() {
            let mut bad = file.clone();
            bad[i] ^= 0x01;
            assert!(matches!(v.unseal("5.png", &bad), Err(Error::Corrupt(_))), "byte {i}");
        }
        for len in 0..file.len() {
            assert!(v.unseal("5.png", &file[..len]).is_err(), "cut to {len}");
        }
        assert!(v.unseal("6.png", &file).is_err(), "files can't be swapped");
        assert!(v.unseal("5.png", b"definitely not ours, and long enough to be a file").is_err());
    }

    #[test]
    fn another_key_is_recognised() {
        let file = vault(1).seal("x", b"synthetic").unwrap();
        assert!(!vault(1).is_foreign(&file) && vault(2).is_foreign(&file));
        assert!(vault(2).unseal("x", &file).is_err());
        let newer = [b"SCM2".as_slice(), &file[4..]].concat();
        assert!(vault(1).is_foreign(&newer) && vault(1).unseal("x", &newer).is_err());
        // Damaged files aren't.
        assert!(!vault(1).is_foreign(b"SCM") && !vault(1).is_foreign(b"") && !vault(1).is_foreign(&[0; 50]));
    }

    #[test]
    fn the_key_is_made_once() {
        let secrets = Arc::new(Secrets::default());
        let file = StoredKey(secrets.clone()).open().unwrap().seal("x", b"synthetic").unwrap();
        assert_eq!(secrets.sets.load(Ordering::SeqCst), 1);
        let stored = secrets.secret.lock().unwrap().clone().unwrap();
        assert_eq!(stored.len(), SECRET_LEN);
        assert_ne!(stored[KEY_MAGIC.len()..], [0; ID_LEN + KEY_LEN]);
        // The next start finds it.
        assert_eq!(StoredKey(secrets.clone()).open().unwrap().unseal("x", &file).unwrap(), b"synthetic");
        assert_eq!(secrets.sets.load(Ordering::SeqCst), 1);
        assert_ne!(*new_secret().unwrap(), *new_secret().unwrap());
    }

    #[test]
    fn an_unreadable_key_is_never_replaced() {
        let denied = Arc::new(Secrets { denied: true, ..Secrets::fixed() });
        let error = StoredKey(denied.clone()).open().err().unwrap();
        assert_eq!(error.to_string(), "reading from the Keychain failed: access was denied");
        for unknown in
            [b"".to_vec(), b"SCK2 from the future".to_vec(), secret(1)[..20].to_vec(), [secret(1), vec![0]].concat()]
        {
            let odd = Arc::new(Secrets::with(unknown));
            assert!(matches!(StoredKey(odd.clone()).open(), Err(Error::Corrupt(_))));
            assert_eq!(odd.sets.load(Ordering::SeqCst), 0);
        }
        assert_eq!(denied.sets.load(Ordering::SeqCst), 0);
        let forgetful = Arc::new(Secrets { forgetful: true, ..Default::default() });
        assert!(StoredKey(forgetful).open().is_err(), "a key that can't be read back isn't used");
    }
}
