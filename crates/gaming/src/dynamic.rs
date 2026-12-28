//! Looking up private macOS functions by name at run time.
//!
//! macOS has no public way to set a panel's brightness or to tell which windows are on a Space.
//! The private functions used instead exist in every version we support, but may disappear.
//! Linking against them would then keep the whole app from starting; resolving them with `dlsym`
//! only costs the one feature, whose caller says what it does without.

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;

/// The address of `name` in any library already loaded into this process.
pub(crate) fn loaded_symbol(name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: `name` is NUL-terminated; RTLD_DEFAULT searches the loaded images.
    NonNull::new(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
}

/// The address of `name` in the library at `path`, which is loaded if necessary and then stays
/// loaded, so the address remains valid for the life of the process.
pub(crate) fn library_symbol(path: &CStr, name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: both strings are NUL-terminated. The handle is never closed.
    unsafe {
        let library = NonNull::new(libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL))?;
        NonNull::new(libc::dlsym(library.as_ptr(), name.as_ptr()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_and_reports_missing_symbols() {
        assert!(loaded_symbol(c"getpid").is_some());
        assert!(loaded_symbol(c"SauronHasNoSuchFunction").is_none());
        let system = c"/usr/lib/libSystem.B.dylib";
        assert!(library_symbol(system, c"getpid").is_some());
        assert!(library_symbol(system, c"SauronHasNoSuchFunction").is_none());
        assert!(library_symbol(c"/no/such/library.dylib", c"getpid").is_none());
    }
}
