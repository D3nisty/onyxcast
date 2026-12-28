//! A display with several pictures in it (`docs/concept.md` §5.16): the
//! main output and any number of scenes, each in a tile of its own with a
//! frame and a name, as a video switcher's multiview.
//!
//! Where the tiles are and what they are called is the caller's business.
//! A scene counts as showing exactly while a tile shows it, so taking the
//! tiles away is all it takes for its sources to rest again.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Mutex;

use onyxcast_obs_sys as sys;
#[cfg(windows)]
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

use crate::context::{current_generation, release_if_alive};
use crate::display::{create_native, destroy_native, display_color, native_window};
use crate::screenshot::render_to_screenshot;
use crate::{AsSource, Context, Error, NativeWindow, Screenshot, Source};

/// What a tile shows.
#[derive(Clone, Copy)]
pub enum TilePicture<'a> {
    /// The main output: what is live.
    Program,
    /// A scene (or any source), laid out on the main canvas.
    Source(&'a dyn AsSource),
}

/// One picture of a [`Multiview`]. Sizes are the display's pixels.
#[derive(Clone, Copy)]
pub struct Tile<'a> {
    /// x, y, width, height, the frame included.
    pub rect: (i32, i32, i32, i32),
    pub picture: TilePicture<'a>,
    /// The frame's width and colour (RGB).
    pub frame: i32,
    pub color: [u8; 3],
    /// Its name: a text source drawn at the bottom, at its own size.
    pub label: Option<&'a Source>,
    /// What is behind the name (RGBA).
    pub label_color: [u8; 4],
}

/// A tile as the graphics thread reads it. Its pointers are references of
/// ours; `picture` (null: the main output) also counts as showing.
struct Shown {
    rect: (i32, i32, i32, i32),
    picture: *mut sys::obs_source_t,
    frame: i32,
    color: [u8; 3],
    label: *mut sys::obs_source_t,
    label_color: [u8; 4],
}

impl Shown {
    fn new(tile: &Tile<'_>) -> Self {
        let picture = match tile.picture {
            TilePicture::Program => std::ptr::null_mut(),
            TilePicture::Source(source) => shown_ref(source.source_ptr()),
        };
        Self {
            rect: tile.rect,
            picture,
            frame: tile.frame,
            color: tile.color,
            label: tile
                .label
                .map_or(std::ptr::null_mut(), |l| shown_ref(l.source_ptr())),
            label_color: tile.label_color,
        }
    }

    /// Gives back what [`Shown::new`] took.
    ///
    /// # Safety
    /// libobs is running and nobody draws this tile any more.
    unsafe fn release(self) {
        for source in [self.picture, self.label] {
            if !source.is_null() {
                // SAFETY: our reference, marked showing once by shown_ref.
                unsafe {
                    sys::obs_source_dec_showing(source);
                    sys::obs_source_release(source);
                }
            }
        }
    }
}

/// A new reference to the live source `raw`, which counts as showing it;
/// null if it is being destroyed.
fn shown_ref(raw: *mut sys::obs_source_t) -> *mut sys::obs_source_t {
    // SAFETY: the caller's handle keeps the source alive during the call.
    unsafe {
        let raw = sys::obs_source_get_ref(raw);
        if !raw.is_null() {
            sys::obs_source_inc_showing(raw);
        }
        raw
    }
}

/// The tiles, shared with the draw callback.
type Tiles = Mutex<Vec<Shown>>;

/// A libobs display that draws [`Tile`]s. The window must stay alive until
/// it is dropped.
pub struct Multiview {
    raw: NonNull<sys::obs_display_t>,
    generation: u64,
    /// Freed after the display is destroyed.
    tiles: *mut Tiles,
}

impl Context {
    /// Creates a [`Multiview`] in `window` (its client size in pixels),
    /// empty and with `background` (RGB) around its tiles.
    pub fn create_multiview(
        &self,
        window: NativeWindow,
        width: u32,
        height: u32,
        [r, g, b]: [u8; 3],
    ) -> Result<Multiview, Error> {
        let init = sys::gs_init_data {
            window: native_window(window),
            cx: width.max(1),
            cy: height.max(1),
            num_backbuffers: 0,
            format: sys::GS_BGRA,
            zsformat: sys::GS_ZS_NONE,
            adapter: 0,
        };
        let tiles: *mut Tiles = Box::into_raw(Box::default());
        // SAFETY: libobs is running (&self); init is only read, and DXGI
        // validates the window. The callback's param lives until after the
        // display is destroyed (see Drop).
        let raw = unsafe {
            let raw = create_native(&init, window, display_color(r, g, b));
            if !raw.is_null() {
                sys::obs_display_add_draw_callback(raw, Some(draw), tiles.cast());
            }
            raw
        };
        let Some(raw) = NonNull::new(raw) else {
            // SAFETY: nothing else has seen the box.
            drop(unsafe { Box::from_raw(tiles) });
            return Err(Error::CreateFailed {
                kind: "display",
                id: format!("window {:#x}", window.0),
            });
        };
        Ok(Multiview {
            raw,
            generation: current_generation(),
            tiles,
        })
    }
}

impl Multiview {
    /// Shows these tiles from now on instead of the ones before. What both
    /// show keeps running without a break.
    pub fn set_tiles(&self, tiles: &[Tile<'_>]) {
        let new: Vec<Shown> = tiles.iter().map(Shown::new).collect();
        // SAFETY: the list lives as long as self. The old tiles are given
        // back only after the swap, so the draw callback can't see them.
        unsafe {
            let old = {
                let mut current = (*self.tiles).lock().unwrap_or_else(|e| e.into_inner());
                std::mem::replace(&mut *current, new)
            };
            for tile in old {
                tile.release();
            }
        }
    }

    /// Tells the display the new size of its window, in physical pixels.
    pub fn resize(&self, width: u32, height: u32) {
        // SAFETY: the display is live; libobs locks it internally.
        unsafe { sys::obs_display_resize(self.raw.as_ptr(), width.max(1), height.max(1)) };
    }

    /// Turns drawing on or off. The tiles' scenes keep running; take the
    /// tiles away too when nobody can see them.
    pub fn set_enabled(&self, enabled: bool) {
        // SAFETY: the display is live.
        unsafe { sys::obs_display_set_enabled(self.raw.as_ptr(), enabled) };
    }

    /// What it draws at this size, on black: for tests, which can't look at
    /// a window. Waits for the GPU like [`Context::screenshot`].
    pub fn snapshot(&self, width: u32, height: u32) -> Result<Screenshot, Error> {
        // SAFETY: the display is live, so libobs is running; the graphics
        // context is held between enter and leave. draw gets the parameter
        // it is registered with.
        unsafe {
            sys::obs_enter_graphics();
            let result = render_to_screenshot((width, height), || {
                draw(self.tiles.cast(), width, height);
            });
            sys::obs_leave_graphics();
            result
        }
    }

    /// Changes the colour around the tiles (RGB).
    pub fn set_background(&self, [r, g, b]: [u8; 3]) {
        // SAFETY: the display is live; libobs stores the value.
        unsafe { sys::obs_display_set_background_color(self.raw.as_ptr(), display_color(r, g, b)) };
    }
}

impl Drop for Multiview {
    fn drop(&mut self) {
        let (raw, tiles) = (self.raw.as_ptr(), self.tiles);
        let mut destroyed = false;
        release_if_alive(self.generation, "Multiview", || {
            destroyed = true;
            // SAFETY: the display is live and ours. Without the callback
            // nobody reads the tiles; destroying it waits for the
            // graphics thread.
            unsafe {
                sys::obs_display_remove_draw_callback(raw, Some(draw), tiles.cast());
                destroy_native(raw);
            }
        });
        if destroyed {
            // SAFETY: the callback that shared the box is gone, and libobs
            // is still running for the releases.
            unsafe {
                let tiles = Box::from_raw(tiles);
                for tile in tiles.into_inner().unwrap_or_else(|e| e.into_inner()) {
                    tile.release();
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use crate::window::window_scale;

/// The scale factor of a window's monitor (1.0 at 96 dpi).
#[cfg(windows)]
pub fn window_scale(window: NativeWindow) -> f32 {
    // SAFETY: a plain query; a dead window gives 0.
    let dpi = unsafe { GetDpiForWindow(window.0 as _) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// Where a name of `text` pixels (width, height) starts in a picture of
/// `width`×`height`: centred at the bottom. One that is too long starts at
/// the left edge, so its beginning can be read.
fn label_place((width, height): (i32, i32), text: (i32, i32), pad: i32) -> (i32, i32) {
    let x = ((width - text.0) / 2).max(pad);
    (x, height - text.1 - pad)
}

/// Draws the tiles. Runs on libobs' graphics thread with the graphics
/// context entered.
unsafe extern "C" fn draw(param: *mut c_void, cx: u32, cy: u32) {
    // SAFETY: param is the tile list, which outlives the callback.
    let tiles = unsafe { &*param.cast::<Tiles>() };
    // Held until drawing is done, so no source can be released meanwhile.
    let Ok(tiles) = tiles.lock() else {
        return;
    };
    if tiles.is_empty() {
        return;
    }
    let mut ovi = MaybeUninit::<sys::obs_video_info>::zeroed();
    // SAFETY: ovi is writable; libobs fills it when video is initialised.
    let ovi = unsafe {
        if !sys::obs_get_video_info(ovi.as_mut_ptr()) {
            return;
        }
        ovi.assume_init()
    };
    let canvas = (ovi.base_width as f32, ovi.base_height as f32);
    // SAFETY: called by libobs inside the display's render pass, where the
    // viewport and projection stacks may be pushed and popped; the tiles'
    // sources are live while we hold the lock.
    unsafe {
        sys::gs_viewport_push();
        sys::gs_projection_push();
        for tile in tiles.iter() {
            draw_tile(tile, canvas, (cx as i32, cy as i32));
        }
        sys::gs_projection_pop();
        sys::gs_viewport_pop();
    }
}

/// # Safety
/// Only inside a display's draw callback, with the tile's sources live.
unsafe fn draw_tile(tile: &Shown, canvas: (f32, f32), (cx, cy): (i32, i32)) {
    let (x, y, w, h) = tile.rect;
    let (px, py) = (x + tile.frame, y + tile.frame);
    let (pw, ph) = (w - 2 * tile.frame, h - 2 * tile.frame);
    if pw <= 0 || ph <= 0 {
        return;
    }
    // SAFETY: per the contract.
    unsafe {
        sys::gs_ortho(0.0, cx as f32, 0.0, cy as f32, -100.0, 100.0);
        sys::gs_set_viewport(0, 0, cx, cy);
        let [r, g, b] = tile.color;
        fill((x, y, w, h), [r, g, b, 0xFF]);
        // Black behind what a scene leaves empty, as in the output.
        fill((px, py, pw, ph), [0, 0, 0, 0xFF]);

        // The viewport cuts off what is outside the canvas.
        sys::gs_ortho(0.0, canvas.0, 0.0, canvas.1, -100.0, 100.0);
        sys::gs_set_viewport(px, py, pw, ph);
        if tile.picture.is_null() {
            sys::obs_render_main_texture();
        } else {
            sys::obs_source_video_render(tile.picture);
        }

        if tile.label.is_null() {
            return;
        }
        let text = (
            sys::obs_source_get_width(tile.label) as i32,
            sys::obs_source_get_height(tile.label) as i32,
        );
        if text.0 == 0 || text.1 == 0 {
            return;
        }
        let pad = (text.1 / 6).max(2);
        let (lx, ly) = label_place((pw, ph), text, pad);
        // One unit is one pixel here, so the text stays sharp.
        sys::gs_ortho(0.0, pw as f32, 0.0, ph as f32, -100.0, 100.0);
        let back = (lx - pad, ly, text.0 + 2 * pad, text.1);
        fill(back, tile.label_color);
        sys::gs_matrix_push();
        sys::gs_matrix_translate3f(lx as f32, ly as f32, 0.0);
        sys::obs_source_video_render(tile.label);
        sys::gs_matrix_pop();
    }
}

/// Fills a rectangle (x, y, width, height) with an RGBA colour, blended.
///
/// # Safety
/// Only inside a display's draw callback (graphics context entered).
unsafe fn fill((x, y, w, h): (i32, i32, i32, i32), rgba: [u8; 4]) {
    let (x0, y0, x1, y1) = (x as f32, y as f32, (x + w) as f32, (y + h) as f32);
    // SAFETY: per the contract; the solid effect is a libobs built-in, and
    // the blend state is pushed and popped around our change.
    unsafe {
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_SOLID);
        if effect.is_null() {
            return;
        }
        let param = sys::gs_effect_get_param_by_name(effect, c"color".as_ptr());
        let color = sys::vec4 {
            __bindgen_anon_1: sys::vec4__bindgen_ty_1 {
                ptr: rgba.map(|c| f32::from(c) / 255.0),
            },
        };
        sys::gs_effect_set_vec4(param, &color);
        sys::gs_blend_state_push();
        sys::gs_enable_blending(true);
        sys::gs_blend_function(sys::GS_BLEND_SRCALPHA, sys::GS_BLEND_INVSRCALPHA);
        while sys::gs_effect_loop(effect, c"Solid".as_ptr()) {
            sys::gs_render_start(true);
            sys::gs_vertex2f(x0, y0);
            sys::gs_vertex2f(x1, y0);
            sys::gs_vertex2f(x0, y1);
            sys::gs_vertex2f(x1, y1);
            sys::gs_render_stop(sys::GS_TRISTRIP);
        }
        sys::gs_blend_state_pop();
    }
}

#[cfg(test)]
mod tests {
    use super::label_place;

    #[test]
    fn names_sit_at_the_bottom() {
        assert_eq!(label_place((320, 180), (100, 20), 4), (110, 156));
        // Too long: from the start.
        assert_eq!(label_place((320, 180), (400, 20), 4), (4, 156));
    }
}
