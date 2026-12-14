//! API keys in Windows Credential Manager.
//!
//! Keys are stored as generic credentials (`CRED_TYPE_GENERIC`, `CRED_PERSIST_LOCAL_MACHINE`)
//! under the target `Sauron/ai/<provider id>`, encrypted by Windows with the user's logon
//! credentials and visible in *Control Panel → Credential Manager → Windows Credentials*.
//! Keys never touch Sauron's config files or logs.

use crate::error::{Error, Result};

/// Prefix of every Sauron AI credential target.
pub const TARGET_PREFIX: &str = "Sauron/ai/";

/// Credential Manager target for a provider: `Sauron/ai/<provider id>`.
pub fn target_name(provider_id: &str) -> String {
    format!("{TARGET_PREFIX}{provider_id}")
}

/// Stores (or replaces) the key for `provider_id`. Surrounding whitespace is trimmed.
pub fn set_key(provider_id: &str, key: &str) -> Result<()> {
    check_id(provider_id)?;
    let key = key.trim();
    if key.is_empty() {
        return Err(Error::Secrets("The API key is empty.".into()));
    }
    if key.len() > MAX_BLOB {
        return Err(Error::Secrets(format!("The API key is too long (max {MAX_BLOB} bytes).")));
    }
    imp::write(&target_name(provider_id), key)
}

/// The stored key, or `None` if there isn't one.
pub fn get_key(provider_id: &str) -> Result<Option<String>> {
    check_id(provider_id)?;
    imp::read(&target_name(provider_id))
}

/// Removes the key. Succeeds if there was none.
pub fn delete_key(provider_id: &str) -> Result<()> {
    check_id(provider_id)?;
    imp::delete(&target_name(provider_id))
}

/// Whether a key is stored (errors count as "no").
pub fn has_key(provider_id: &str) -> bool {
    matches!(get_key(provider_id), Ok(Some(_)))
}

/// `CRED_MAX_CREDENTIAL_BLOB_SIZE`.
const MAX_BLOB: usize = 2560;

fn check_id(provider_id: &str) -> Result<()> {
    if provider_id.trim().is_empty() {
        return Err(Error::Secrets("Provider id is empty.".into()));
    }
    Ok(())
}

/// Decodes a credential blob: UTF-8 (what we write), falling back to UTF-16LE
/// (what some other tools write).
fn decode_blob(bytes: &[u8]) -> Option<String> {
    if let Ok(s) = std::str::from_utf8(bytes)
        && !s.contains('\0')
    {
        return Some(s.to_owned());
    }
    if bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16(&units).ok().map(|s| s.trim_end_matches('\0').to_owned());
    }
    None
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
        CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::decode_blob;
    use crate::error::{Error, Result};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn is_not_found(e: &windows::core::Error) -> bool {
        e.code() == ERROR_NOT_FOUND.to_hresult()
    }

    pub fn write(target: &str, key: &str) -> Result<()> {
        let mut target_w = wide(target);
        let mut user_w = wide("Sauron");
        let mut blob = key.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_mut_ptr()),
            Comment: PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(user_w.as_mut_ptr()),
        };
        // SAFETY: every pointer in `cred` refers to a live, NUL-terminated (strings) or
        // correctly sized (blob) buffer owned by this frame; CredWriteW copies them.
        let result = unsafe { CredWriteW(&cred, 0) };
        blob.fill(0);
        result.map_err(|e| Error::Secrets(format!("Couldn't save the API key to Windows Credential Manager: {e}")))
    }

    pub fn read(target: &str) -> Result<Option<String>> {
        let target_w = wide(target);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target_w` is NUL-terminated and outlives the call; `cred` receives a
        // buffer allocated by the system that we release with CredFree below.
        match unsafe { CredReadW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred) } {
            Ok(()) => {
                // SAFETY: on success `cred` points at a valid CREDENTIALW whose blob holds
                // `CredentialBlobSize` bytes; we copy out before freeing.
                let key = unsafe {
                    let c = &*cred;
                    let bytes = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                    };
                    let key = decode_blob(bytes);
                    CredFree(cred as *const _);
                    key
                };
                match key {
                    Some(k) if !k.trim().is_empty() => Ok(Some(k.trim().to_owned())),
                    Some(_) => Ok(None),
                    None => Err(Error::Secrets(
                        "The stored API key isn't valid text. Enter it again in Settings → AI.".into(),
                    )),
                }
            }
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(Error::Secrets(format!("Couldn't read the API key from Windows Credential Manager: {e}"))),
        }
    }

    pub fn delete(target: &str) -> Result<()> {
        let target_w = wide(target);
        // SAFETY: `target_w` is NUL-terminated and outlives the call.
        match unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(Error::Secrets(format!("Couldn't remove the API key from Windows Credential Manager: {e}"))),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::error::{Error, Result};

    fn unsupported<T>() -> Result<T> {
        Err(Error::Secrets("Credential storage is only available on Windows.".into()))
    }

    pub fn write(_target: &str, _key: &str) -> Result<()> {
        unsupported()
    }

    pub fn read(_target: &str) -> Result<Option<String>> {
        unsupported()
    }

    pub fn delete(_target: &str) -> Result<()> {
        unsupported()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_names() {
        assert_eq!(target_name("anthropic"), "Sauron/ai/anthropic");
        assert_eq!(target_name("my-lm-studio"), "Sauron/ai/my-lm-studio");
    }

    #[test]
    fn validation_happens_before_touching_the_vault() {
        // These all fail before any Credential Manager call.
        assert!(matches!(set_key("", "k"), Err(Error::Secrets(_))));
        assert!(matches!(set_key("x", "   "), Err(Error::Secrets(_))));
        assert!(matches!(set_key("x", &"k".repeat(MAX_BLOB + 1)), Err(Error::Secrets(_))));
        assert!(matches!(get_key(" "), Err(Error::Secrets(_))));
        assert!(matches!(delete_key(""), Err(Error::Secrets(_))));
        assert!(!has_key(""));
    }

    #[test]
    fn blob_decoding() {
        assert_eq!(decode_blob(b"sk-ant-123").as_deref(), Some("sk-ant-123"));
        let utf16: Vec<u8> = "sk-utf16".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_blob(&utf16).as_deref(), Some("sk-utf16"));
        assert_eq!(decode_blob(&[0xff, 0xfe, 0x00]), None);
    }

    /// Writes to the REAL Windows Credential Manager (target `Sauron/ai/__sauron_ai_selftest__`),
    /// then deletes the entry. Run manually:
    /// `cargo test --manifest-path crates/ai/Cargo.toml -- --ignored credential_manager_round_trip`
    #[test]
    #[ignore = "writes to the real Windows Credential Manager"]
    fn credential_manager_round_trip() {
        let id = "__sauron_ai_selftest__";
        delete_key(id).unwrap();
        assert_eq!(get_key(id).unwrap(), None);
        assert!(!has_key(id));
        set_key(id, "  sk-test-1  ").unwrap();
        assert_eq!(get_key(id).unwrap().as_deref(), Some("sk-test-1"));
        set_key(id, "sk-test-2").unwrap();
        assert_eq!(get_key(id).unwrap().as_deref(), Some("sk-test-2"));
        assert!(has_key(id));
        delete_key(id).unwrap();
        delete_key(id).unwrap();
        assert_eq!(get_key(id).unwrap(), None);
    }
}
