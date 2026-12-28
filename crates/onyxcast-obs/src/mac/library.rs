//! Libraries loaded at run time.

use std::ffi::{CStr, CString, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

/// Loads the library at `path`, or by a name that is found like those the
/// app was linked with. It is never unloaded.
pub(crate) fn open(path: &Path) -> Option<NonNull<c_void>> {
    let name = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a NUL-terminated name; the library's own start-up code runs,
    // as for any library of the app.
    let found = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if found.is_null() {
        // SAFETY: gives a message valid until the next such call here.
        let why = unsafe { CStr::from_ptr(libc::dlerror()) };
        log::debug!("{}: {}", path.display(), why.to_string_lossy());
    }
    NonNull::new(found)
}

/// A function or variable of a loaded library.
pub(crate) fn symbol(library: NonNull<c_void>, name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: a library that stays loaded, and a NUL-terminated name.
    NonNull::new(unsafe { libc::dlsym(library.as_ptr(), name.as_ptr()) })
}

/// The files of all libraries this process has loaded.
pub(crate) fn loaded() -> Vec<PathBuf> {
    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_name(index: u32) -> *const std::ffi::c_char;
    }
    // SAFETY: an index past the end gives null; libraries are never
    // unloaded here, so the names stay valid.
    unsafe {
        (0.._dyld_image_count())
            .map(|i| _dyld_get_image_name(i))
            .filter(|name| !name.is_null())
            .map(|name| std::ffi::OsStr::from_bytes(CStr::from_ptr(name).to_bytes()).into())
            .collect()
    }
}
