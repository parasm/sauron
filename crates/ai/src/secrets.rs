//! API keys in the system's credential store: Windows Credential Manager or the macOS Keychain.
//! Keys never touch Sauron's config files or logs.
//!
//! **Windows.** Keys are stored as generic credentials (`CRED_TYPE_GENERIC`,
//! `CRED_PERSIST_LOCAL_MACHINE`) under the target `Sauron/ai/<provider id>`, encrypted by Windows
//! with the user's logon credentials and visible in *Control Panel → Credential Manager → Windows
//! Credentials*.
//!
//! **macOS.** Keys are generic passwords in the login keychain, with the service `Sauron` and the
//! account `Sauron/ai/<provider id>`, visible in *Keychain Access*. The app that saved a key reads
//! it back silently. Any other app needs the user's permission, and a differently signed Sauron
//! counts as another app (an ad-hoc signed build after every change). macOS then shows a dialog
//! that blocks the caller until it is answered, so call [`get_key`], [`set_key`] and
//! [`delete_key`] from a background thread there. [`has_key`] never asks. Saving a key again makes
//! it belong to the build that saves it, which ends the questions after an update.
//!
//! **Elsewhere** there is no store: every function that needs one returns [`Error::Secrets`].

use crate::error::{Error, Result};

/// Prefix of every Sauron AI credential target.
pub const TARGET_PREFIX: &str = "Sauron/ai/";

/// Credential Manager target, or Keychain account, for a provider: `Sauron/ai/<provider id>`.
pub fn target_name(provider_id: &str) -> String {
    format!("{TARGET_PREFIX}{provider_id}")
}

/// Stores (or replaces) the key for `provider_id`. Surrounding whitespace is trimmed.
///
/// On macOS replacing means removing the old key first, so if saving then fails there is none; the
/// error says so, and [`has_key`] tells.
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
///
/// On macOS this looks at the Keychain item's attributes only: the key isn't decrypted and no
/// dialog appears, so it is fine on the UI thread. "Yes" doesn't promise that the user will let
/// this build of Sauron read the key.
pub fn has_key(provider_id: &str) -> bool {
    check_id(provider_id).is_ok() && matches!(imp::exists(&target_name(provider_id)), Ok(true))
}

/// `CRED_MAX_CREDENTIAL_BLOB_SIZE`. The Keychain takes more, but no API key is that long.
const MAX_BLOB: usize = 2560;

fn check_id(provider_id: &str) -> Result<()> {
    if provider_id.trim().is_empty() {
        return Err(Error::Secrets("Provider id is empty.".into()));
    }
    Ok(())
}

/// The key in a stored blob, trimmed. A blank one counts as no key.
#[cfg(any(windows, target_os = "macos", test))]
fn key_from_blob(bytes: &[u8]) -> Result<Option<String>> {
    match decode_blob(bytes) {
        Some(k) if !k.trim().is_empty() => Ok(Some(k.trim().to_owned())),
        Some(_) => Ok(None),
        None => Err(Error::Secrets("The stored API key isn't valid text. Enter it again in Settings → AI.".into())),
    }
}

/// Decodes a credential blob: UTF-8 (what we write), falling back to UTF-16LE
/// (what some other tools write).
#[cfg(any(windows, target_os = "macos", test))]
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

    use super::key_from_blob;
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
                unsafe {
                    let c = &*cred;
                    let bytes = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                    };
                    let key = key_from_blob(bytes);
                    CredFree(cred as *const _);
                    key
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

    /// Credential Manager never asks, so reading the key is as good as looking for it.
    pub fn exists(target: &str) -> Result<bool> {
        Ok(read(target)?.is_some())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use sauron_mac::keychain;
    use security_framework::item::{ItemClass, ItemSearchOptions};

    use super::key_from_blob;
    use crate::error::{Error, Result};

    /// The service all of Sauron's Keychain items share; the account tells them apart.
    const SERVICE: &str = "Sauron";

    /// `errSecUserCanceled`: the user closed the Keychain dialog.
    const CANCELLED: i32 = -128;
    /// `errSecAuthFailed`: the user chose Deny.
    const DENIED: i32 = -25293;
    /// `errSecItemNotFound`
    const NOT_FOUND: i32 = -25300;
    /// `errSecInteractionNotAllowed`: the keychain is locked and macOS can't ask for its password.
    const LOCKED: i32 = -25308;

    pub fn write(target: &str, key: &str) -> Result<()> {
        // If the search fails, saving still works: it then updates the item that is there.
        let replaces = matches!(exists(target), Ok(true));
        save(replaces, || keychain::delete(SERVICE, target), || keychain::set(SERVICE, target, key.as_bytes()))
    }

    /// Saves a key with `add`, after taking the one it `replaces` away with `delete`.
    ///
    /// `add` alone would update the existing item. That changes the secret but not the list of apps
    /// that may read it, so a key saved by an earlier, differently signed build would go on belonging
    /// to that build, and macOS would go on asking the user about this one.
    ///
    /// The old key isn't put back if `add` fails: that would mean reading it first, for which macOS
    /// may have to ask, and the user is replacing it anyway.
    pub(super) fn save(
        replaces: bool,
        delete: impl FnOnce() -> sauron_mac::Result<()>,
        add: impl FnOnce() -> sauron_mac::Result<()>,
    ) -> Result<()> {
        const SAVE: &str = "Couldn't save the API key to the Keychain";
        if !replaces {
            return add().map_err(|e| failed(SAVE, &e));
        }
        delete().map_err(|e| failed(SAVE, &e))?;
        add()
            .map_err(|e| failed("The old API key was removed from the Keychain, but the new one couldn't be saved", &e))
    }

    pub fn read(target: &str) -> Result<Option<String>> {
        let stored =
            keychain::get(SERVICE, target).map_err(|e| failed("Couldn't read the API key from the Keychain", &e))?;
        let Some(mut blob) = stored else { return Ok(None) };
        let key = key_from_blob(&blob);
        blob.fill(0);
        key
    }

    pub fn delete(target: &str) -> Result<()> {
        keychain::delete(SERVICE, target).map_err(|e| failed("Couldn't remove the API key from the Keychain", &e))
    }

    /// Asks for the item's attributes only. macOS guards the secret, not the attributes, so this
    /// decrypts nothing and shows no dialog, whichever app saved the key.
    pub fn exists(target: &str) -> Result<bool> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(target)
            .load_attributes(true)
            .search();
        match found {
            Ok(items) => Ok(!items.is_empty()),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => {
                let e = sauron_mac::Error::Os(e.code(), "searching the Keychain");
                Err(failed("Couldn't look for the API key in the Keychain", &e))
            }
        }
    }

    /// `what` failed, with advice for the cases the user can do something about.
    pub(super) fn failed(what: &str, e: &sauron_mac::Error) -> Error {
        Error::Secrets(match e {
            sauron_mac::Error::Os(CANCELLED | DENIED, _) => format!(
                "{what}: access wasn't allowed. Try again and choose Always Allow, or remove the key in \
                 Settings → AI and add it again."
            ),
            sauron_mac::Error::Os(LOCKED, _) => {
                format!("{what}: it is locked. Unlock it in Keychain Access and try again.")
            }
            e => format!("{what}: {e}"),
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use crate::error::{Error, Result};

    fn unsupported<T>() -> Result<T> {
        Err(Error::Secrets("Credential storage is only available on Windows and macOS.".into()))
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

    pub fn exists(_target: &str) -> Result<bool> {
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
        // These all fail before any call to Credential Manager or the Keychain.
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

    #[test]
    fn stored_blobs_become_keys() {
        assert_eq!(key_from_blob(b" sk-ant-123\n").unwrap().as_deref(), Some("sk-ant-123"));
        assert_eq!(key_from_blob(b"").unwrap(), None);
        assert_eq!(key_from_blob(b"  \n").unwrap(), None);
        let err = key_from_blob(&[0xff, 0xfe, 0x00]).unwrap_err();
        assert!(matches!(err, Error::Secrets(ref m) if m.contains("isn't valid text")), "{err:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keychain_failures_say_what_to_do() {
        let message = |status| imp::failed("Couldn't read it", &sauron_mac::Error::Os(status, "reading")).to_string();
        for refused in [-128, -25293] {
            assert!(message(refused).contains("Always Allow"), "{}", message(refused));
        }
        assert!(message(-25308).contains("locked"), "{}", message(-25308));
        assert_eq!(message(-50), "Couldn't read it: reading failed (error -50)");
    }

    /// The steps only, with stand-ins for the Keychain.
    #[cfg(target_os = "macos")]
    #[test]
    fn replacing_a_key_makes_a_new_keychain_item() {
        use std::cell::RefCell;
        let run = |replaces, delete: sauron_mac::Result<()>, add: sauron_mac::Result<()>| {
            let steps = RefCell::new(Vec::new());
            let result = imp::save(
                replaces,
                || {
                    steps.borrow_mut().push("delete");
                    delete
                },
                || {
                    steps.borrow_mut().push("add");
                    add
                },
            );
            (steps.into_inner(), result.map_err(|e| e.to_string()))
        };
        let locked = || Err(sauron_mac::Error::Os(-25308, "using the Keychain"));

        assert_eq!(run(false, Ok(()), Ok(())), (vec!["add"], Ok(())));
        assert_eq!(run(true, Ok(()), Ok(())), (vec!["delete", "add"], Ok(())));

        // The old key stays if it can't be removed, and the user is told when it is gone.
        let (steps, result) = run(true, locked(), Ok(()));
        assert_eq!(steps, ["delete"]);
        assert!(result.unwrap_err().starts_with("Couldn't save the API key to the Keychain: it is locked"));
        let (steps, result) = run(true, Ok(()), locked());
        assert_eq!(steps, ["delete", "add"]);
        assert!(result.unwrap_err().starts_with("The old API key was removed"));
        assert!(run(false, Ok(()), locked()).1.unwrap_err().starts_with("Couldn't save the API key"));
    }

    /// Only looks for an item nobody has: nothing is written or decrypted, and macOS doesn't ask.
    /// It shows that the Keychain accepts the attribute search (a malformed one is an error).
    #[cfg(target_os = "macos")]
    #[test]
    fn looking_for_a_missing_key_is_not_an_error() {
        assert_eq!(imp::exists(&target_name("__sauron_ai_no_such_provider__")), Ok(false));
        assert!(!has_key("__sauron_ai_no_such_provider__"));
    }

    /// Writes to the REAL Windows Credential Manager or login keychain (`Sauron/ai/__sauron_ai_selftest__`),
    /// then deletes the entry. Run manually:
    /// `cargo test --manifest-path crates/ai/Cargo.toml -- --ignored credential_store_round_trip`
    #[test]
    #[ignore = "writes to (and cleans up) the real Windows Credential Manager or login keychain"]
    fn credential_store_round_trip() {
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
