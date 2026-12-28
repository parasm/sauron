//! Secrets in the user's login keychain, as generic passwords identified by a service and an
//! account name.
//!
//! macOS lets the app that stored an item read it back silently, and asks the user before any
//! other app may. "The same app" is decided by the code signature: a build signed with a
//! certificate stays the same app across versions, an ad-hoc signed one becomes a new app with
//! every change, and the user is asked once after each update. The question blocks the caller, so
//! use these functions from a worker thread.

use security_framework::base::Error as SecurityError;
use security_framework::passwords;

use crate::{Error, Result};

/// `errSecItemNotFound`
const NOT_FOUND: i32 = -25300;

/// Stores a secret, replacing an existing one.
pub fn set(service: &str, account: &str, secret: &[u8]) -> Result<()> {
    passwords::set_generic_password(service, account, secret).map_err(|e| os("saving to the Keychain", &e))
}

/// Reads a secret; `None` when there is none.
pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>> {
    let options = passwords::PasswordOptions::new_generic_password(service, account);
    found(passwords::generic_password(options).map_err(|e| e.code()), "reading from the Keychain")
}

/// Deletes a secret. Not having one is fine.
pub fn delete(service: &str, account: &str) -> Result<()> {
    let result = passwords::delete_generic_password(service, account).map_err(|e| e.code());
    found(result, "deleting from the Keychain").map(|_| ())
}

fn os(what: &'static str, error: &SecurityError) -> Error {
    Error::Os(error.code(), what)
}

/// "No such item" is an answer, not an error.
fn found<T>(result: Result<T, i32>, what: &'static str) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(NOT_FOUND) => Ok(None),
        Err(status) => Err(Error::Os(status, what)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        assert_eq!(found(Ok(7), "reading"), Ok(Some(7)));
        assert_eq!(found::<()>(Err(-25300), "reading"), Ok(None));
        let denied = found::<()>(Err(-25293), "reading from the Keychain").unwrap_err();
        assert_eq!(denied, Error::Os(-25293, "reading from the Keychain"));
        assert_eq!(denied.to_string(), "reading from the Keychain failed: access was denied");
        assert_eq!(os("saving", &SecurityError::from_code(-128)).to_string(), "saving failed: cancelled");
    }

    /// Changes state: `cargo test --manifest-path crates/mac/Cargo.toml -- --ignored keychain`
    /// Adds an item `dev.sauron.test` to the login keychain, reads, replaces and deletes it.
    #[test]
    #[ignore = "writes to (and cleans up) the user's login keychain"]
    fn round_trip() {
        let (service, account) = ("dev.sauron.test", "round-trip");
        delete(service, account).unwrap();
        assert_eq!(get(service, account), Ok(None));
        set(service, account, b"first").unwrap();
        assert_eq!(get(service, account), Ok(Some(b"first".to_vec())));
        set(service, account, b"second \x00\xff").unwrap();
        assert_eq!(get(service, account), Ok(Some(b"second \x00\xff".to_vec())));
        delete(service, account).unwrap();
        delete(service, account).unwrap();
        assert_eq!(get(service, account), Ok(None));
    }
}
