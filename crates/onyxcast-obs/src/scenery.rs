//! Backgrounds, frames and panels painted by the graphics card
//! (`docs/concept.md` §5.53). A source of [`crate::FrameSourceType`] with
//! `gpu` says once what it shows ([`crate::FrameSink::paint`]); from then on
//! a shader draws it, moving or not, at no cost for the processor.

use std::ffi::{CStr, CString, c_char};
use std::sync::{Mutex, PoisonError};

use onyxcast_obs_sys as sys;

/// Once round takes so long, in nanoseconds. All movement closes in it.
const ROUND: u64 = 120_000_000_000;
/// Where the movement stands while it is off: a nice moment.
const STILL: f32 = 0.17;

/// What is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Design {
    /// Soft lights that drift.
    Aurora,
    /// A grid to the horizon with a sun.
    Grid,
    /// Bubbles that rise.
    Bubbles,
    /// Slanted bands.
    Stripes,
    /// Stars and clouds of colour.
    Stars,
    /// Two colours, calm.
    Plain,
    /// A line around nothing, for a camera or a game.
    Frame,
    /// The same, filled with the base colour, for text.
    Panel,
}

impl Design {
    pub const ALL: [Self; 8] = [
        Self::Aurora,
        Self::Grid,
        Self::Bubbles,
        Self::Stripes,
        Self::Stars,
        Self::Plain,
        Self::Frame,
        Self::Panel,
    ];

    /// Its technique in `scenery.effect`.
    fn technique(self) -> &'static CStr {
        match self {
            Self::Aurora => c"Aurora",
            Self::Grid => c"Grid",
            Self::Bubbles => c"Bubbles",
            Self::Stripes => c"Stripes",
            Self::Stars => c"Stars",
            Self::Plain => c"Plain",
            Self::Frame => c"Frame",
            Self::Panel => c"Panel",
        }
    }
}

/// A painted picture; colours are 0xAABBGGRR, like OBS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scenery {
    pub design: Design,
    pub width: u32,
    pub height: u32,
    pub base: u32,
    pub first: u32,
    pub second: u32,
    /// Of frames and panels, in pixels: the line's width, the corners'
    /// radius and how far the light around the line reaches.
    pub line: f32,
    pub corner: f32,
    pub glow: f32,
    /// The corners are cut instead of round.
    pub cut: bool,
    pub moves: bool,
}

/// The shader, shared by all sources: compiling it takes a moment.
struct Effect {
    raw: *mut sys::gs_effect_t,
    size: *mut sys::gs_eparam_t,
    turn: *mut sys::gs_eparam_t,
    colors: [*mut sys::gs_eparam_t; 3],
    /// Line, corner, cut, glow.
    edge: [*mut sys::gs_eparam_t; 4],
}

/// How many sources there are, and the shader while there is one.
struct Users {
    count: usize,
    effect: Option<Effect>,
    /// It couldn't be compiled: once is enough.
    broken: bool,
}

// SAFETY: the pointers are only used inside the graphics context, which
// libobs lets one thread hold at a time.
unsafe impl Send for Users {}

static USERS: Mutex<Users> = Mutex::new(Users {
    count: 0,
    effect: None,
    broken: false,
});

/// A source that paints came; [`leave`] for each one that goes.
pub(crate) fn join() {
    USERS.lock().unwrap_or_else(PoisonError::into_inner).count += 1;
}

pub(crate) fn leave() {
    let gone = {
        let mut users = USERS.lock().unwrap_or_else(PoisonError::into_inner);
        users.count = users.count.saturating_sub(1);
        if users.count > 0 {
            return;
        }
        users.broken = false;
        users.effect.take()
    };
    if let Some(effect) = gone {
        // SAFETY: the effect was made in the graphics context and nobody
        // has it any more; obs_enter_graphics takes the context.
        unsafe {
            sys::obs_enter_graphics();
            sys::gs_effect_destroy(effect.raw);
            sys::obs_leave_graphics();
        }
    }
}

impl Effect {
    /// Compiles it.
    ///
    /// # Safety
    /// In the graphics context.
    unsafe fn new() -> Option<Self> {
        let code = CString::new(include_str!("scenery.effect")).ok()?;
        let mut error: *mut c_char = std::ptr::null_mut();
        // SAFETY: in the graphics context; the strings are NUL-terminated;
        // libobs allocates the error text, freed here.
        unsafe {
            let name = c"onyxcast scenery.effect";
            let raw = sys::gs_effect_create(code.as_ptr(), name.as_ptr(), &mut error);
            if !error.is_null() {
                let text = CStr::from_ptr(error).to_string_lossy();
                log::error!("the shader of the backgrounds: {text}");
                sys::bfree(error.cast());
            }
            if raw.is_null() {
                return None;
            }
            let param = |name: &CStr| sys::gs_effect_get_param_by_name(raw, name.as_ptr());
            Some(Self {
                raw,
                size: param(c"size"),
                turn: param(c"turn"),
                colors: [param(c"base"), param(c"first"), param(c"second")],
                edge: [
                    param(c"line_width"),
                    param(c"corner"),
                    param(c"cut"),
                    param(c"glow"),
                ],
            })
        }
    }

    /// # Safety
    /// In the graphics context, while a source is being rendered.
    unsafe fn draw(&self, scenery: &Scenery) {
        let turn = if scenery.moves {
            // SAFETY: only reads a time.
            let now = unsafe { sys::obs_get_video_frame_time() };
            ((now % ROUND) as f64 / ROUND as f64) as f32
        } else {
            STILL
        };
        let size = sys::vec2 {
            __bindgen_anon_1: sys::vec2__bindgen_ty_1 {
                ptr: [scenery.width as f32, scenery.height as f32],
            },
        };
        let cut = if scenery.cut { 1.0 } else { 0.0 };
        // SAFETY: in the graphics context; the parameters belong to the
        // effect and libobs copies the values. The loop ends after the
        // technique's passes.
        unsafe {
            sys::gs_effect_set_vec2(self.size, &size);
            sys::gs_effect_set_float(self.turn, turn);
            for (param, color) in
                self.colors
                    .iter()
                    .zip([scenery.base, scenery.first, scenery.second])
            {
                sys::gs_effect_set_color(*param, argb(color));
            }
            for (param, value) in
                self.edge
                    .iter()
                    .zip([scenery.line, scenery.corner, cut, scenery.glow])
            {
                sys::gs_effect_set_float(*param, value);
            }
            // The colours are as stored, not in linear light.
            let before = sys::gs_framebuffer_srgb_enabled();
            sys::gs_enable_framebuffer_srgb(false);
            while sys::gs_effect_loop(self.raw, scenery.design.technique().as_ptr()) {
                sys::gs_draw_sprite(std::ptr::null_mut(), 0, scenery.width, scenery.height);
            }
            sys::gs_enable_framebuffer_srgb(before);
        }
    }
}

/// `gs_effect_set_color` wants 0xAARRGGBB.
fn argb(color: u32) -> u32 {
    let [r, g, b, a] = color.to_le_bytes();
    u32::from_le_bytes([b, g, r, a])
}

/// Draws it.
///
/// # Safety
/// In the graphics context, while a source is being rendered.
pub(crate) unsafe fn draw(scenery: &Scenery) {
    let mut users = USERS.lock().unwrap_or_else(PoisonError::into_inner);
    if users.effect.is_none() && !users.broken {
        // SAFETY: the caller's.
        users.effect = unsafe { Effect::new() };
        users.broken = users.effect.is_none();
    }
    if let Some(effect) = &users.effect {
        // SAFETY: the caller's.
        unsafe { effect.draw(scenery) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_for_the_shader() {
        assert_eq!(argb(0x8033_2211), 0x8011_2233);
    }

    #[test]
    fn every_design_has_a_technique() {
        let code = include_str!("scenery.effect");
        for design in Design::ALL {
            let name = design.technique().to_str().unwrap();
            assert!(code.contains(&format!("technique {name} ")), "{name}");
        }
    }
}
