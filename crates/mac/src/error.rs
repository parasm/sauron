//! The crate's error type.

use std::fmt;

/// Shown when Accessibility is missing. The wording is part of the port's conventions
/// (`docs/MACOS.md`).
pub(crate) const NOT_TRUSTED: &str = "Allow Sauron under System Settings → Privacy & Security → Accessibility";

/// What went wrong. The messages are written for the user and never contain clipboard contents,
/// typed text or secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The Accessibility permission is missing. Offer [`crate::permissions::prompt_accessibility`].
    NotTrusted,
    /// The window, application or process doesn't exist (any more).
    NotFound,
    /// macOS, or this particular window or application, can't do that. The text says why.
    NotSupported(&'static str),
    /// The other application didn't answer in time.
    Timeout,
    /// Another Accessibility error (an `AXError` code).
    Ax(i32),
    /// A system call failed: the status (`errno` when positive, `OSStatus` when negative) and
    /// what was being done.
    Os(i32, &'static str),
    /// An AppleScript failed; the script's own error message.
    Script(String),
}

/// Crate-wide result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Plain words for the `OSStatus` codes users actually run into.
fn status_text(status: i32) -> Option<&'static str> {
    Some(match status {
        -128 => "cancelled",
        -25291 => "no keychain is available",
        -25293 => "access was denied",
        -25299 => "the item already exists",
        -25300 => "the item doesn't exist",
        -25308 => "the keychain is locked",
        _ => return None,
    })
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotTrusted => f.write_str(NOT_TRUSTED),
            Error::NotFound => f.write_str("the window or application no longer exists"),
            Error::NotSupported(why) => f.write_str(why),
            Error::Timeout => f.write_str("the application didn't respond in time"),
            Error::Ax(code) => write!(f, "Accessibility error {code}"),
            Error::Os(status, what) if *status > 0 => {
                write!(f, "{what} failed: {}", std::io::Error::from_raw_os_error(*status))
            }
            Error::Os(status, what) => match status_text(*status) {
                Some(text) => write!(f, "{what} failed: {text}"),
                None => write!(f, "{what} failed (error {status})"),
            },
            Error::Script(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_for_people() {
        assert_eq!(
            Error::NotTrusted.to_string(),
            "Allow Sauron under System Settings → Privacy & Security → Accessibility"
        );
        assert_eq!(Error::NotSupported("this window can't be resized").to_string(), "this window can't be resized");
        assert_eq!(Error::Script("Music got an error".into()).to_string(), "Music got an error");
        assert_eq!(Error::Ax(-25200).to_string(), "Accessibility error -25200");
    }

    #[test]
    fn os_errors_name_the_operation_and_the_reason() {
        assert_eq!(
            Error::Os(libc::EPERM, "ending the process").to_string(),
            "ending the process failed: Operation not permitted (os error 1)"
        );
        assert_eq!(
            Error::Os(-25293, "reading the Keychain").to_string(),
            "reading the Keychain failed: access was denied"
        );
        assert_eq!(Error::Os(-50, "reading the Keychain").to_string(), "reading the Keychain failed (error -50)");
    }
}
