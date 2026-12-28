//! DPAPI (`CryptProtectData`) encryption bound to the current Windows user.
//!
//! Every file is `MAGIC || CryptProtectData(plain)`.

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

use crate::vault::{KeySource, Vault};
use crate::{Error, Result};

const FILE_MAGIC: &[u8; 4] = b"SCH1";

/// Extra entropy so other DPAPI users of the same account cannot decrypt our files by accident.
const ENTROPY: &[u8] = b"Sauron.ClipboardHistory.v1";

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    // DPAPI never writes through input blobs; the `*mut` is a C API artefact.
    CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
}

/// Copies a DPAPI output blob, wipes it and frees it.
unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        v
    }
}

/// Encrypts `plain` for the current user.
fn protect(plain: &[u8]) -> windows::core::Result<Vec<u8>> {
    if plain.len() > u32::MAX as usize {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG));
    }
    let (input, entropy) = (blob(plain), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy as *const _),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )?;
        Ok(take(out))
    }
}

/// Decrypts data produced by [`protect`] (same user, same entropy). Fails on tampering.
fn unprotect(cipher: &[u8]) -> windows::core::Result<Vec<u8>> {
    if cipher.len() > u32::MAX as usize {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG));
    }
    let (input, entropy) = (blob(cipher), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, Some(&entropy as *const _), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        Ok(take(out))
    }
}

/// The user's DPAPI key: always there, nothing to ask.
pub(crate) struct Dpapi;

impl KeySource for Dpapi {
    fn is_instant(&self) -> bool {
        true
    }

    fn open(&self) -> Result<Box<dyn Vault>> {
        Ok(Box::new(Dpapi))
    }
}

impl Vault for Dpapi {
    fn seal(&self, _name: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let cipher = protect(plain)?;
        let mut out = Vec::with_capacity(FILE_MAGIC.len() + cipher.len());
        out.extend_from_slice(FILE_MAGIC);
        out.extend_from_slice(&cipher);
        Ok(out)
    }

    fn unseal(&self, _name: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let cipher = sealed.strip_prefix(FILE_MAGIC.as_slice()).ok_or(Error::Corrupt("unknown file format"))?;
        unprotect(cipher).map_err(|_| Error::Corrupt("decryption failed (different user or damaged file)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let plain = b"synthetic test payload \x00\x01\x02 \xff".repeat(100);
        let cipher = protect(&plain).unwrap();
        assert_ne!(cipher, plain);
        assert!(!cipher.windows(9).any(|w| w == b"synthetic"));
        assert_eq!(unprotect(&cipher).unwrap(), plain);
    }

    #[test]
    fn empty_round_trip() {
        let cipher = protect(b"").unwrap();
        assert_eq!(unprotect(&cipher).unwrap(), b"");
    }

    #[test]
    fn tampering_is_detected() {
        let mut cipher = protect(b"synthetic").unwrap();
        let n = cipher.len();
        cipher[n - 5] ^= 0x55;
        assert!(unprotect(&cipher).is_err());
        assert!(unprotect(b"definitely not dpapi").is_err());
    }

    #[test]
    fn files_are_marked() {
        let file = Dpapi.seal("5.png", b"synthetic").unwrap();
        assert!(file.starts_with(FILE_MAGIC));
        assert_eq!(Dpapi.unseal("5.png", &file).unwrap(), b"synthetic");
        assert!(matches!(Dpapi.unseal("5.png", b"other"), Err(Error::Corrupt(_))));
    }
}
