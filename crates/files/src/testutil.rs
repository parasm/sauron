//! Helpers for unit tests that run on both systems.

use std::path::PathBuf;

/// An absolute path that need not exist: `abs("u/Docs")` is `C:\u\Docs` or `/u/Docs`.
pub(crate) fn abs(path: &str) -> PathBuf {
    if cfg!(windows) { PathBuf::from(format!(r"C:\{}", path.replace('/', r"\"))) } else { PathBuf::from(format!("/{path}")) }
}
