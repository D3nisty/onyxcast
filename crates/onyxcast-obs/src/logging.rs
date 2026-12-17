//! Routes libobs' own log output (`blog`) to the `log` crate, target `libobs`.

use std::ffi::{CStr, c_char, c_int, c_void};

use onyxcast_obs_sys as sys;

/// Installs the handler. libobs keeps one global handler, so this is
/// idempotent and the handler stays installed for the life of the process.
pub(crate) fn install() {
    // SAFETY: `handler` matches log_handler_t and needs no parameter.
    unsafe { sys::base_set_log_handler(Some(handler), std::ptr::null_mut()) };
}

unsafe extern "C" fn handler(
    level: c_int,
    format: *const c_char,
    args: sys::va_list,
    _: *mut c_void,
) {
    let level = match level as u32 {
        l if l <= sys::LOG_ERROR as u32 => log::Level::Error,
        l if l <= sys::LOG_WARNING as u32 => log::Level::Warn,
        l if l <= sys::LOG_INFO as u32 => log::Level::Info,
        _ => log::Level::Debug,
    };
    if !log::log_enabled!(target: "libobs", level) {
        return;
    }

    let mut text = sys::dstr {
        array: std::ptr::null_mut(),
        len: 0,
        capacity: 0,
    };
    // SAFETY: libobs passes a valid printf format and matching va_list.
    // dstr_vprintf allocates text.array with bmalloc; we free it with bfree.
    unsafe {
        sys::dstr_vprintf(&mut text, format, args);
        if !text.array.is_null() {
            let message = CStr::from_ptr(text.array).to_string_lossy();
            log::log!(target: "libobs", level, "{}", message.trim_end());
            sys::bfree(text.array.cast());
        }
    }
}
