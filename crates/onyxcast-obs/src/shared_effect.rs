//! A shader that all sources of one kind share: compiling it takes a
//! moment, so it is done when the first of them is drawn, and the shader
//! goes with the last.

use std::ffi::{CStr, CString, c_char};
use std::sync::{Mutex, PoisonError};

use onyxcast_obs_sys as sys;

pub(crate) struct SharedEffect<P> {
    name: &'static CStr,
    code: &'static str,
    /// Finds the shader's parameters; called in the graphics context.
    params: unsafe fn(*mut sys::gs_effect_t) -> P,
    state: Mutex<State<P>>,
}

struct State<P> {
    /// How many sources there are.
    count: usize,
    made: Option<(*mut sys::gs_effect_t, P)>,
    /// It couldn't be compiled: once is enough.
    broken: bool,
}

// SAFETY: the pointers are only used inside the graphics context, which
// libobs lets one thread hold at a time.
unsafe impl<P> Send for State<P> {}

impl<P> SharedEffect<P> {
    pub(crate) const fn new(
        name: &'static CStr,
        code: &'static str,
        params: unsafe fn(*mut sys::gs_effect_t) -> P,
    ) -> Self {
        Self {
            name,
            code,
            params,
            state: Mutex::new(State {
                count: 0,
                made: None,
                broken: false,
            }),
        }
    }

    /// A source came; [`SharedEffect::leave`] for each one that goes.
    pub(crate) fn join(&self) {
        (self.state.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .count += 1;
    }

    pub(crate) fn leave(&self) {
        let gone = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.count = state.count.saturating_sub(1);
            if state.count > 0 {
                return;
            }
            state.broken = false;
            state.made.take()
        };
        if let Some((raw, _)) = gone {
            // SAFETY: the effect was made in the graphics context and nobody
            // has it any more; obs_enter_graphics takes the context.
            unsafe {
                sys::obs_enter_graphics();
                sys::gs_effect_destroy(raw);
                sys::obs_leave_graphics();
            }
        }
    }

    /// Draws with it, unless it can't be compiled.
    ///
    /// # Safety
    /// In the graphics context.
    pub(crate) unsafe fn with(&self, draw: impl FnOnce(*mut sys::gs_effect_t, &P)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.made.is_none() && !state.broken {
            // SAFETY: the caller's.
            state.made = unsafe { self.compile() };
            state.broken = state.made.is_none();
        }
        if let Some((raw, params)) = &state.made {
            draw(*raw, params);
        }
    }

    /// # Safety
    /// In the graphics context.
    unsafe fn compile(&self) -> Option<(*mut sys::gs_effect_t, P)> {
        let code = CString::new(self.code).ok()?;
        let mut error: *mut c_char = std::ptr::null_mut();
        // SAFETY: in the graphics context; the strings are NUL-terminated;
        // libobs allocates the error text, freed here.
        unsafe {
            let raw = sys::gs_effect_create(code.as_ptr(), self.name.as_ptr(), &mut error);
            if !error.is_null() {
                let text = CStr::from_ptr(error).to_string_lossy();
                log::error!("{}: {text}", self.name.to_string_lossy());
                sys::bfree(error.cast());
            }
            (!raw.is_null()).then(|| (raw, (self.params)(raw)))
        }
    }
}

/// A parameter of the effect by its name.
///
/// # Safety
/// In the graphics context; the effect is live.
pub(crate) unsafe fn param(raw: *mut sys::gs_effect_t, name: &CStr) -> *mut sys::gs_eparam_t {
    // SAFETY: the caller's; the name is NUL-terminated.
    unsafe { sys::gs_effect_get_param_by_name(raw, name.as_ptr()) }
}

/// `gs_effect_set_color` wants 0xAARRGGBB; OBS keeps 0xAABBGGRR.
pub(crate) fn argb(color: u32) -> u32 {
    let [r, g, b, a] = color.to_le_bytes();
    u32::from_le_bytes([b, g, r, a])
}

#[cfg(test)]
mod tests {
    #[test]
    fn colours_for_the_shader() {
        assert_eq!(super::argb(0x8033_2211), 0x8011_2233);
    }
}
