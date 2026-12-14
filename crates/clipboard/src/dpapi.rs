//! DPAPI (`CryptProtectData`) encryption bound to the current Windows user.

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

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
pub(crate) fn protect(plain: &[u8]) -> windows::core::Result<Vec<u8>> {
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
pub(crate) fn unprotect(cipher: &[u8]) -> windows::core::Result<Vec<u8>> {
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
}
