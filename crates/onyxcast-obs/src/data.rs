//! Settings objects (`obs_data_t`).

use std::ffi::CString;
use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

/// A settings object passed to sources, encoders and outputs.
///
/// ```ignore
/// let settings = Data::new().set_string("path", "out.mkv").set_int("bitrate", 6000);
/// ```
pub struct Data {
    raw: NonNull<sys::obs_data_t>,
}

impl Data {
    pub fn new() -> Self {
        // SAFETY: obs_data_create has no preconditions and works without a
        // running libobs core; it returns a new object with one reference.
        let raw = unsafe { sys::obs_data_create() };
        Self {
            raw: NonNull::new(raw).expect("obs_data_create returned null"),
        }
    }

    pub fn set_string(self, key: &str, value: &str) -> Self {
        let (key, value) = (cstring(key), cstring(value));
        // SAFETY: self.raw is a live obs_data_t; both strings are valid for
        // the call and libobs copies them.
        unsafe { sys::obs_data_set_string(self.as_ptr(), key.as_ptr(), value.as_ptr()) };
        self
    }

    pub fn set_int(self, key: &str, value: i64) -> Self {
        let key = cstring(key);
        // SAFETY: as in set_string.
        unsafe { sys::obs_data_set_int(self.as_ptr(), key.as_ptr(), value) };
        self
    }

    pub fn set_bool(self, key: &str, value: bool) -> Self {
        let key = cstring(key);
        // SAFETY: as in set_string.
        unsafe { sys::obs_data_set_bool(self.as_ptr(), key.as_ptr(), value) };
        self
    }

    pub fn set_double(self, key: &str, value: f64) -> Self {
        let key = cstring(key);
        // SAFETY: as in set_string.
        unsafe { sys::obs_data_set_double(self.as_ptr(), key.as_ptr(), value) };
        self
    }

    /// Nests another settings object, e.g. the `font` of a text source.
    pub fn set_obj(self, key: &str, value: &Data) -> Self {
        let key = cstring(key);
        // SAFETY: both objects are live; libobs takes its own reference to
        // `value`.
        unsafe { sys::obs_data_set_obj(self.as_ptr(), key.as_ptr(), value.as_ptr()) };
        self
    }

    /// Sets a list of settings objects, e.g. the files of a slide show.
    pub fn set_list(self, key: &str, items: &[Data]) -> Self {
        let key = cstring(key);
        // SAFETY: all objects are live; the list takes its own references
        // to the items, and the settings one to the list, whose first
        // reference is released here.
        unsafe {
            let list = sys::obs_data_array_create();
            for item in items {
                sys::obs_data_array_push_back(list, item.as_ptr());
            }
            sys::obs_data_set_array(self.as_ptr(), key.as_ptr(), list);
            sys::obs_data_array_release(list);
        }
        self
    }

    /// Settings from a JSON object; `None` if `json` isn't valid JSON or
    /// contains a NUL.
    pub fn from_json(json: &str) -> Option<Self> {
        let json = CString::new(json).ok()?;
        // SAFETY: json is a valid C string for the call. libobs returns a
        // new object with one reference, or null if parsing failed.
        let raw = unsafe { sys::obs_data_create_from_json(json.as_ptr()) };
        NonNull::new(raw).map(Self::from_owned)
    }

    /// The settings as JSON, e.g. for logging or saving.
    pub fn to_json(&self) -> String {
        // SAFETY: self.raw is live. The returned string is owned by the
        // obs_data_t and stays valid until it changes; we copy it at once.
        unsafe {
            let json = sys::obs_data_get_json(self.as_ptr());
            if json.is_null() {
                return String::new();
            }
            std::ffi::CStr::from_ptr(json)
                .to_string_lossy()
                .into_owned()
        }
    }

    /// Takes over one reference to `raw`.
    pub(crate) fn from_owned(raw: NonNull<sys::obs_data_t>) -> Self {
        Self { raw }
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::obs_data_t {
        self.raw.as_ptr()
    }
}

impl Default for Data {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference. obs_data_t is freed with bfree
        // and needs no running core, so this is safe even after obs_shutdown.
        unsafe { sys::obs_data_release(self.as_ptr()) };
    }
}

/// libobs keys and values never contain NUL; a NUL is a programming error.
pub(crate) fn cstring(s: &str) -> CString {
    CString::new(s).expect("string passed to libobs contains a NUL byte")
}
