//! Looking up functions by name at run time.
//!
//! A handful of functions this crate wants are private or deprecated: they exist in every macOS
//! version we support, but may disappear. Linking against them would keep the whole app from
//! starting the day they do; resolving them with `dlsym` only costs the one feature, which then
//! uses its documented fallback.

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;

/// The address of `name` in any library loaded into this process.
///
/// Every function we look up lives in ApplicationServices or Carbon, which this crate links.
pub(crate) fn symbol(name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: `name` is NUL-terminated; RTLD_DEFAULT searches the already loaded images.
    NonNull::new(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
}

/// Declares `fn $getter() -> Option<$signature>`, resolved once.
macro_rules! optional_function {
    ($(#[$doc:meta])* $getter:ident = $name:literal as $signature:ty) => {
        $(#[$doc])*
        fn $getter() -> Option<$signature> {
            static FOUND: std::sync::OnceLock<Option<$signature>> = std::sync::OnceLock::new();
            *FOUND.get_or_init(|| {
                let address = $crate::dynamic::symbol($name)?;
                // SAFETY: the symbol is the C function of that name, whose signature is `$signature`
                // (stated and justified at the declaration); function pointers are pointer-sized.
                Some(unsafe { std::mem::transmute::<std::ptr::NonNull<std::ffi::c_void>, $signature>(address) })
            })
        }
    };
}
pub(crate) use optional_function;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_and_reports_missing_symbols() {
        assert!(symbol(c"getpid").is_some());
        assert!(symbol(c"SauronHasNoSuchFunction").is_none());
    }
}
