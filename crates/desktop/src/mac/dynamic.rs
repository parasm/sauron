//! Looking up private functions by name at run time.
//!
//! They exist in every macOS version Sauron supports, but may disappear. Linked, they would keep
//! the whole app from starting that day; resolved with `dlsym`, they only cost the one feature,
//! which then uses its fallback. (`sauron-mac` does the same for its own.)

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;

/// The address of `name` in any library loaded into this process. What we look up lives in the
/// window server's client library, which comes with CoreGraphics (linked by `sauron-mac`).
pub(super) fn symbol(name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: `name` is NUL-terminated; RTLD_DEFAULT searches the images already loaded.
    NonNull::new(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
}

/// Declares `fn $getter() -> Option<$signature>`, resolved once.
macro_rules! optional_function {
    ($(#[$doc:meta])* $getter:ident = $name:literal as $signature:ty) => {
        $(#[$doc])*
        fn $getter() -> Option<$signature> {
            static FOUND: std::sync::OnceLock<Option<$signature>> = std::sync::OnceLock::new();
            *FOUND.get_or_init(|| {
                let address = super::dynamic::symbol($name)?;
                // SAFETY: the symbol is the C function of that name, whose signature is stated at
                // the declaration; function pointers are pointer-sized.
                Some(unsafe { std::mem::transmute::<std::ptr::NonNull<std::ffi::c_void>, $signature>(address) })
            })
        }
    };
}
pub(super) use optional_function;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_and_reports_missing_symbols() {
        assert!(symbol(c"getpid").is_some());
        assert!(symbol(c"SauronHasNoSuchFunction").is_none());
    }
}
