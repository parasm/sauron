//! The crate's error type. Every message is written to be shown to the user as-is.

use std::fmt;

/// Result alias used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong in `sauron-ai`.
///
/// `Display` produces a short, user-facing sentence (e.g. *"Ollama isn't running on
/// localhost:11434. Start Ollama and try again."*), so the app can show errors directly.
/// The variants let the app react programmatically, e.g. show an "Add key" button for
/// [`Error::MissingKey`] or [`Error::Auth`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// No provider with this id is configured.
    UnknownProvider(String),
    /// The provider needs an API key and none is stored. Carries the provider id.
    MissingKey {
        /// Provider id, e.g. `"anthropic"`.
        provider_id: String,
        /// Human-readable message.
        message: String,
    },
    /// The provider configuration is unusable (missing base URL, empty model, bad header…).
    Config(String),
    /// HTTP 401/403: the key was rejected or lacks permission.
    Auth {
        /// HTTP status (401 or 403).
        status: u16,
        /// Human-readable message.
        message: String,
    },
    /// HTTP 404: unknown model or endpoint.
    NotFound(String),
    /// HTTP 429.
    RateLimited {
        /// Seconds from the `retry-after` header, when the provider sent one.
        retry_after: Option<u64>,
        /// Human-readable message.
        message: String,
    },
    /// HTTP 5xx (including Anthropic's 529 "overloaded").
    Server {
        /// HTTP status.
        status: u16,
        /// Human-readable message.
        message: String,
    },
    /// Any other unsuccessful HTTP status (400, 402, 413, 422, …).
    Http {
        /// HTTP status.
        status: u16,
        /// Human-readable message.
        message: String,
    },
    /// The provider couldn't be reached (refused, DNS, TLS, reset…).
    Connect(String),
    /// A configured timeout expired.
    Timeout(String),
    /// The provider reported an error mid-stream, or the stream was malformed or cut short.
    Stream(String),
    /// The request was cancelled by the caller.
    Cancelled,
    /// Windows Credential Manager or macOS Keychain failure (including the user saying no).
    Secrets(String),
    /// Chat / command store failure (I/O or corrupt JSON).
    Store(String),
    /// A chat or command with this id doesn't exist.
    Missing(String),
}

impl Error {
    /// The HTTP status behind this error, if it came from an HTTP response.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Auth { status, .. } | Error::Server { status, .. } | Error::Http { status, .. } => Some(*status),
            Error::NotFound(_) => Some(404),
            Error::RateLimited { .. } => Some(429),
            _ => None,
        }
    }

    /// Whether trying again later might succeed (rate limits, server errors, network trouble).
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::RateLimited { .. } | Error::Server { .. } | Error::Connect(_) | Error::Timeout(_))
    }

    /// Whether the user should be sent to Settings to add or fix an API key.
    pub fn needs_key(&self) -> bool {
        matches!(self, Error::MissingKey { .. } | Error::Auth { status: 401, .. })
    }

    /// Short machine-friendly name, safe to log (never contains provider text).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Error::UnknownProvider(_) => "unknown_provider",
            Error::MissingKey { .. } => "missing_key",
            Error::Config(_) => "config",
            Error::Auth { .. } => "auth",
            Error::NotFound(_) => "not_found",
            Error::RateLimited { .. } => "rate_limited",
            Error::Server { .. } => "server",
            Error::Http { .. } => "http",
            Error::Connect(_) => "connect",
            Error::Timeout(_) => "timeout",
            Error::Stream(_) => "stream",
            Error::Cancelled => "cancelled",
            Error::Secrets(_) => "secrets",
            Error::Store(_) => "store",
            Error::Missing(_) => "missing",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownProvider(id) => write!(f, "No AI provider called \"{id}\" is configured."),
            Error::MissingKey { message, .. }
            | Error::Auth { message, .. }
            | Error::RateLimited { message, .. }
            | Error::Server { message, .. }
            | Error::Http { message, .. } => f.write_str(message),
            Error::Config(m)
            | Error::NotFound(m)
            | Error::Connect(m)
            | Error::Timeout(m)
            | Error::Stream(m)
            | Error::Secrets(m)
            | Error::Store(m) => f.write_str(m),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Missing(id) => write!(f, "\"{id}\" doesn't exist."),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_helpers() {
        let e = Error::RateLimited { retry_after: Some(3), message: "slow down".into() };
        assert_eq!(e.status(), Some(429));
        assert!(e.is_transient());
        assert_eq!(e.to_string(), "slow down");
        assert!(Error::Auth { status: 401, message: String::new() }.needs_key());
        assert!(!Error::Auth { status: 403, message: String::new() }.needs_key());
        assert!(Error::MissingKey { provider_id: "x".into(), message: String::new() }.needs_key());
        assert_eq!(Error::NotFound("nope".into()).status(), Some(404));
        assert_eq!(Error::Cancelled.to_string(), "Cancelled.");
        assert_eq!(Error::Stream("x".into()).kind_name(), "stream");
        assert!(!Error::Config("x".into()).is_transient());
    }
}
