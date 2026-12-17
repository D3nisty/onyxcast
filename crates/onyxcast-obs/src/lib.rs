//! Safe Rust wrapper around libobs.
//!
//! This crate is the engine boundary (see `docs/concept.md` §2): nothing above
//! it sees libobs types or raw pointers. It grows phase by phase; phase 0 only
//! starts and stops libobs.

#![cfg(windows)]

use std::ffi::{CStr, CString};
use std::fmt;
use std::marker::PhantomData;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use onyxcast_obs_sys as sys;

pub use sys::PINNED_VERSION;

/// libobs has one global core per process. This guards against a second
/// [`Context`] while the first is alive.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Errors from the libobs wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A [`Context`] already exists in this process.
    AlreadyStarted,
    /// `obs_startup` returned false.
    StartupFailed,
    /// A string passed to libobs contained a NUL byte.
    InteriorNul,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::AlreadyStarted => f.write_str("libobs is already running in this process"),
            Error::StartupFailed => f.write_str("libobs failed to start (obs_startup)"),
            Error::InteriorNul => f.write_str("string contains a NUL byte"),
        }
    }
}

impl std::error::Error for Error {}

/// The running libobs core. Shuts libobs down when dropped.
///
/// libobs expects to be shut down on the thread that started it, so a
/// `Context` is neither `Send` nor `Sync`.
pub struct Context {
    _not_send: PhantomData<*const ()>,
}

impl Context {
    /// Starts libobs with the given locale (e.g. `"en-US"`).
    pub fn startup(locale: &str) -> Result<Self, Error> {
        let locale = CString::new(locale).map_err(|_| Error::InteriorNul)?;
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyStarted);
        }
        // SAFETY: `locale` is a valid NUL-terminated string that outlives the
        // call (libobs copies it). Null module config path and profiler name
        // store are documented as allowed. ACTIVE ensures we are the only
        // caller, so libobs is not already initialised.
        let ok = unsafe { sys::obs_startup(locale.as_ptr(), ptr::null(), ptr::null_mut()) };
        if !ok {
            ACTIVE.store(false, Ordering::SeqCst);
            return Err(Error::StartupFailed);
        }
        Ok(Self {
            _not_send: PhantomData,
        })
    }

    /// Whether libobs reports itself as initialised.
    pub fn is_initialized(&self) -> bool {
        // SAFETY: no preconditions; reads a global flag.
        unsafe { sys::obs_initialized() }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: this Context started libobs on this thread (it is !Send),
        // and it is the only one, so shutting down here is balanced.
        unsafe { sys::obs_shutdown() };
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// The version of the libobs that is actually loaded, e.g. `"33.0.3"`.
pub fn version() -> &'static str {
    // SAFETY: returns a pointer to a static, NUL-terminated string inside
    // obs.dll, which stays loaded for the life of the process.
    let raw = unsafe { CStr::from_ptr(sys::obs_get_version_string()) };
    raw.to_str().unwrap_or("unknown")
}

/// Memory blocks libobs has allocated and not freed yet. Should be 0 after a
/// clean shutdown; anything else is a reference leak.
pub fn outstanding_allocations() -> i64 {
    // SAFETY: no preconditions; reads a global counter.
    i64::from(unsafe { sys::bnum_allocs() })
}
