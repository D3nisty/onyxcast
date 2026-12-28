//! Routes libobs' own log output (`blog`) to the `log` crate, target `libobs`.

use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, MutexGuard, PoisonError};

use onyxcast_obs_sys as sys;

static SECRETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn secrets() -> MutexGuard<'static, Vec<String>> {
    SECRETS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Leaves `secret` out of everything libobs and its plugins log from now
/// on, e.g. a web page's own messages with its address in them.
pub fn keep_out_of_logs(secret: &str) {
    let mut secrets = secrets();
    if !secret.is_empty() && !secrets.iter().any(|s| s == secret) {
        secrets.push(secret.to_owned());
    }
}

fn redacted(message: &str) -> Cow<'_, str> {
    let mut message = Cow::Borrowed(message);
    for secret in secrets().iter().filter(|s| !s.is_empty()) {
        if message.contains(secret) {
            message = Cow::Owned(message.replace(secret, "<secret>"));
        }
    }
    message
}

/// Installs the handler. libobs keeps one global handler, so this is
/// idempotent and the handler stays installed for the life of the process.
pub(crate) fn install() {
    // SAFETY: `handler` matches log_handler_t and needs no parameter.
    unsafe { sys::base_set_log_handler(Some(handler), std::ptr::null_mut()) };
}

#[cfg(windows)]
type Arguments = sys::va_list;

/// A pointer on every kind of Mac; the bindings are made for Intel's.
#[cfg(target_os = "macos")]
type Arguments = *mut sys::__va_list_tag;

unsafe extern "C" fn handler(level: c_int, format: *const c_char, args: Arguments, _: *mut c_void) {
    let level = match level as u32 {
        l if l <= sys::LOG_ERROR as u32 => log::Level::Error,
        l if l <= sys::LOG_WARNING as u32 => log::Level::Warn,
        l if l <= sys::LOG_INFO as u32 => log::Level::Info,
        _ => log::Level::Debug,
    };
    if !log::log_enabled!(target: "libobs", level) {
        return;
    }

    // SAFETY: libobs passes a NUL-terminated format.
    if says_captions(unsafe { CStr::from_ptr(format) }.to_bytes()) {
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
            log::log!(target: "libobs", level, "{}", redacted(message.trim_end()));
            sys::bfree(text.array.cast());
        }
    }
}

/// libobs logs every caption it sends (at debug level): what the streamer
/// said isn't for the log.
fn says_captions(format: &[u8]) -> bool {
    [&b"Caption text"[..], b"Sending caption"]
        .iter()
        .any(|start| format.starts_with(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_stay_out() {
        keep_out_of_logs("s3cretStream");
        keep_out_of_logs("s3cretStream");
        keep_out_of_logs("");
        assert_eq!(
            redacted("page https://x/#view=s3cretStream&a (s3cretStream)"),
            "page https://x/#view=<secret>&a (<secret>)"
        );
        assert_eq!(redacted("nothing here"), "nothing here");
    }

    #[test]
    fn captions_stay_out_of_the_log() {
        // As in libobs 33.0.3's obs-output.c.
        assert!(says_captions(b"Caption text: %s"));
        assert!(says_captions(b"Sending caption: %f \"%s\""));
        assert!(!says_captions(b"Output '%s': stopping"));
    }
}
