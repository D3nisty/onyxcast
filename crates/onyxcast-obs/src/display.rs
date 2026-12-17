//! Preview displays: libobs renders the program output into a native window.
//!
//! A display owns a swap chain on a window handle and redraws it every frame
//! on libobs' graphics thread. No frames are copied into the UI
//! (`docs/concept.md` §3.3).

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};

/// A native window handle (`HWND`) as a plain number, so it can be sent to
/// the thread that owns the libobs core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeWindow(pub isize);

/// A libobs display: renders the main view (letterboxed to keep its aspect
/// ratio) into a window. Stops rendering and destroys its swap chain on drop.
///
/// The window must stay alive until the display is dropped.
pub struct Display {
    raw: NonNull<sys::obs_display_t>,
    generation: u64,
}

impl Display {
    /// # Safety
    /// libobs must be running. `window` is only handed to DXGI, which
    /// rejects invalid handles.
    pub(crate) unsafe fn create(
        window: NativeWindow,
        width: u32,
        height: u32,
        background: u32,
    ) -> Option<Self> {
        let init = sys::gs_init_data {
            window: sys::gs_window {
                hwnd: window.0 as *mut c_void,
            },
            cx: width.max(1),
            cy: height.max(1),
            num_backbuffers: 0,
            format: sys::GS_BGRA,
            zsformat: sys::GS_ZS_NONE,
            adapter: 0,
        };
        // SAFETY: per the contract; init is fully initialised and only read.
        // The draw callback has no state, so its param is null.
        let raw = unsafe {
            let raw = sys::obs_display_create(&init, background);
            if !raw.is_null() {
                sys::obs_display_add_draw_callback(raw, Some(draw_main), ptr::null_mut());
            }
            raw
        };
        NonNull::new(raw).map(|raw| Self {
            raw,
            generation: current_generation(),
        })
    }

    /// Tells the display the new size of its window, in physical pixels.
    pub fn resize(&self, width: u32, height: u32) {
        // SAFETY: the display is live; libobs locks it internally.
        unsafe { sys::obs_display_resize(self.raw.as_ptr(), width.max(1), height.max(1)) };
    }

    /// Turns rendering on or off. A disabled display costs no GPU time.
    pub fn set_enabled(&self, enabled: bool) {
        // SAFETY: the display is live.
        unsafe { sys::obs_display_set_enabled(self.raw.as_ptr(), enabled) };
    }

    /// Changes the colour around the letterboxed canvas (RGB).
    pub fn set_background(&self, [r, g, b]: [u8; 3]) {
        // SAFETY: the display is live; libobs stores the value.
        unsafe { sys::obs_display_set_background_color(self.raw.as_ptr(), display_color(r, g, b)) };
    }

    pub fn is_enabled(&self) -> bool {
        // SAFETY: the display is live.
        unsafe { sys::obs_display_enabled(self.raw.as_ptr()) }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        release_if_alive(self.generation, "Display", || {
            // SAFETY: the display is live and ours. Removing the callback
            // first means it can't run while the display is torn down;
            // obs_display_destroy waits for the graphics thread.
            unsafe {
                sys::obs_display_remove_draw_callback(raw, Some(draw_main), ptr::null_mut());
                sys::obs_display_destroy(raw);
            }
        });
    }
}

/// Packs an RGB colour the way `obs_display_create` expects it (0xAABBGGRR).
pub(crate) fn display_color(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r)
}

/// The largest `w`×`h` rectangle with the aspect ratio of `base` that fits
/// in `area`, centred: `(x, y, w, h)`.
pub(crate) fn letterbox(base: (u32, u32), area: (u32, u32)) -> (i32, i32, i32, i32) {
    let (bw, bh) = (f64::from(base.0.max(1)), f64::from(base.1.max(1)));
    let (aw, ah) = (f64::from(area.0), f64::from(area.1));
    let scale = (aw / bw).min(ah / bh);
    let (w, h) = ((bw * scale).round(), (bh * scale).round());
    let x = ((aw - w) / 2.0).floor();
    let y = ((ah - h) / 2.0).floor();
    (x as i32, y as i32, w as i32, h as i32)
}

/// Draws the main view into the display, scaled to fit. Runs on libobs'
/// graphics thread with the graphics context entered.
unsafe extern "C" fn draw_main(_param: *mut c_void, cx: u32, cy: u32) {
    let mut ovi = MaybeUninit::<sys::obs_video_info>::zeroed();
    // SAFETY: ovi is writable; libobs fills it when video is initialised.
    if !unsafe { sys::obs_get_video_info(ovi.as_mut_ptr()) } {
        return;
    }
    // SAFETY: obs_get_video_info returned true, so ovi is initialised.
    let ovi = unsafe { ovi.assume_init() };
    if ovi.base_width == 0 || ovi.base_height == 0 {
        return;
    }
    let (x, y, w, h) = letterbox((ovi.base_width, ovi.base_height), (cx, cy));
    // SAFETY: called by libobs inside the display's render pass, where the
    // graphics context is current and the viewport and projection stacks
    // may be pushed and popped.
    unsafe {
        sys::gs_viewport_push();
        sys::gs_projection_push();
        sys::gs_ortho(
            0.0,
            ovi.base_width as f32,
            0.0,
            ovi.base_height as f32,
            -100.0,
            100.0,
        );
        sys::gs_set_viewport(x, y, w, h);
        sys::obs_render_main_texture();
        sys::gs_projection_pop();
        sys::gs_viewport_pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_fits_and_centres() {
        assert_eq!(letterbox((1920, 1080), (1920, 1080)), (0, 0, 1920, 1080));
        // Wider area: bars left and right.
        assert_eq!(letterbox((1920, 1080), (1000, 360)), (180, 0, 640, 360));
        // Taller area: bars top and bottom.
        assert_eq!(letterbox((1920, 1080), (640, 500)), (0, 70, 640, 360));
        assert_eq!(letterbox((1920, 1080), (0, 0)), (0, 0, 0, 0));
    }

    #[test]
    fn colour_is_abgr() {
        assert_eq!(display_color(0x0E, 0x0F, 0x12), 0xFF12_0F0E);
    }
}
