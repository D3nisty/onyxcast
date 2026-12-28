//! Preview displays: libobs renders the program output into a native window.
//!
//! A display owns a swap chain on a window handle and redraws it every frame
//! on libobs' graphics thread. No frames are copied into the UI
//! (`docs/concept.md` §3.3).

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::geometry::{HANDLE, ItemBox};
use crate::objects::item_box;
use crate::view::PreviewView;
use crate::{AsSource, Canvas, SceneItem};

/// A native window handle (`HWND`; on macOS a view, for a window the one
/// with its content) as a plain number, so it can be sent to
/// the thread that owns the libobs core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeWindow(pub isize);

/// A libobs display: renders the main view, or one source such as a scene
/// (letterboxed to keep its aspect ratio), into a window. Stops rendering and destroys its swap chain on drop.
///
/// The window must stay alive until the display is dropped.
pub struct Display {
    raw: NonNull<sys::obs_display_t>,
    generation: u64,
    /// Shared with the draw callback on the graphics thread; freed after
    /// the display is destroyed.
    shared: *mut Shared,
}

/// What the draw callback reads: the scene item outlined in the preview (one
/// reference to it, or null) and the source shown instead of the main view
/// (one reference that also counts as showing it, or null).
struct Shared {
    selection: Mutex<Selection>,
    source: Mutex<*mut sys::obs_source_t>,
    /// The canvas shown instead of the main one (one reference to it), or
    /// null.
    canvas: Mutex<*mut sys::obs_canvas_t>,
    /// Show the source at its own size (letterboxed) instead of on the canvas.
    own_size: std::sync::atomic::AtomicBool,
    /// How large the canvas is shown, and which part of it.
    view: Mutex<PreviewView>,
    /// Draw the safe-area guides over the canvas.
    safe_areas: AtomicBool,
    /// Their colour, packed `0xRRGGBBAA`.
    safe_area_color: AtomicU32,
}

/// The outlined item and the group it is in, one reference to each or null.
type Selection = (*mut sys::obs_sceneitem_t, *mut sys::obs_sceneitem_t);

/// The safe-area guides' colour until one is set: white at 60 %.
const DEFAULT_SAFE_AREA_COLOR: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x99];

impl Display {
    /// # Safety
    /// libobs must be running. `window` is only handed to DXGI, which
    /// rejects invalid handles; on macOS that is done here.
    pub(crate) unsafe fn create(
        window: NativeWindow,
        width: u32,
        height: u32,
        background: u32,
    ) -> Option<Self> {
        let init = sys::gs_init_data {
            window: native_window(window),
            cx: width.max(1),
            cy: height.max(1),
            num_backbuffers: 0,
            format: sys::GS_BGRA,
            zsformat: sys::GS_ZS_NONE,
            adapter: 0,
        };
        let shared = Box::into_raw(Box::new(Shared {
            selection: Mutex::new((std::ptr::null_mut(), std::ptr::null_mut())),
            source: Mutex::new(std::ptr::null_mut()),
            canvas: Mutex::new(std::ptr::null_mut()),
            own_size: AtomicBool::new(false),
            view: Mutex::new(PreviewView::default()),
            safe_areas: AtomicBool::new(false),
            safe_area_color: AtomicU32::new(u32::from_be_bytes(DEFAULT_SAFE_AREA_COLOR)),
        }));
        // SAFETY: per the contract; init is fully initialised and only read.
        // The callback's param is the shared state, which lives until after
        // the display is destroyed (see Drop).
        let raw = unsafe {
            let raw = create_native(&init, window, background);
            if !raw.is_null() {
                sys::obs_display_add_draw_callback(raw, Some(draw_main), shared.cast());
            }
            raw
        };
        let Some(raw) = NonNull::new(raw) else {
            // SAFETY: nothing else has seen the box.
            drop(unsafe { Box::from_raw(shared) });
            return None;
        };
        Some(Self {
            raw,
            generation: current_generation(),
            shared,
        })
    }

    /// Outlines this item in the preview (with resize handles), or nothing.
    pub fn set_selection(&self, item: Option<&SceneItem>) {
        self.set_member_selection(item, None);
    }

    /// [`Display::set_selection`] for an item in `group`, an item of the
    /// scene shown.
    pub fn set_member_selection(&self, item: Option<&SceneItem>, group: Option<&SceneItem>) {
        let raw = |item: Option<&SceneItem>| item.map_or(std::ptr::null_mut(), SceneItem::raw);
        let new = (raw(item), raw(group));
        // SAFETY: the selection lives as long as self. The items (if any)
        // are live; we take our own references and release the old ones,
        // under the lock so the draw callback never sees a released item.
        // libobs passes over null for both.
        unsafe {
            let mut current = (*self.shared)
                .selection
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sys::obs_sceneitem_addref(new.0);
            sys::obs_sceneitem_addref(new.1);
            let old = std::mem::replace(&mut *current, new);
            sys::obs_sceneitem_release(old.0);
            sys::obs_sceneitem_release(old.1);
        }
    }

    /// Shows `source` (usually a scene) instead of the main view, or the main
    /// view again with `None`. The source counts as showing while here, so
    /// its sources run even when no output shows it.
    pub fn set_source(&self, source: Option<&dyn AsSource>) {
        // SAFETY: the shared state lives as long as self. The source (if
        // any) is live; we take our own reference and mark it showing, and
        // undo both for the old one, under the lock so the draw callback
        // never sees a released source.
        unsafe {
            let new = source.map_or(std::ptr::null_mut(), |s| {
                let raw = sys::obs_source_get_ref(s.source_ptr());
                if !raw.is_null() {
                    sys::obs_source_inc_showing(raw);
                }
                raw
            });
            let mut current = (*self.shared)
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let old = std::mem::replace(&mut *current, new);
            drop(current);
            release_shown(old);
        }
    }

    /// Shows another canvas than the main one, or the main one again with
    /// `None`. A source from [`Display::set_source`] is laid out on it too.
    /// Holds the canvas until it is changed.
    pub fn set_canvas(&self, canvas: Option<&Canvas>) {
        // SAFETY: the shared state lives as long as self. The canvas (if
        // any) is live; we take our own reference, and release the old one
        // once the draw callback can't see it any more.
        unsafe {
            let new = canvas.map_or(std::ptr::null_mut(), |c| {
                sys::obs_canvas_get_ref(c.as_ptr())
            });
            let mut current = (*self.shared)
                .canvas
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let old = std::mem::replace(&mut *current, new);
            drop(current);
            sys::obs_canvas_release(old);
        }
    }

    /// Fits the shown source to the display at its own size (e.g. a browser
    /// page for interacting) instead of where it sits on the canvas, also
    /// if the stream doesn't show it.
    pub fn set_source_own_size(&self, own: bool) {
        // SAFETY: the shared state lives as long as self.
        unsafe { (*self.shared).own_size.store(own, Ordering::Relaxed) };
    }

    /// How large the canvas is shown, and which part of it. A source shown
    /// at its own size always fits.
    pub fn set_view(&self, view: PreviewView) {
        // SAFETY: the shared state lives as long as self.
        let shared = unsafe { &*self.shared };
        *shared.view.lock().unwrap_or_else(|e| e.into_inner()) = view;
    }

    /// Shows or hides the safe-area guides over the canvas. They are never
    /// drawn over a source shown at its own size.
    pub fn set_safe_areas(&self, shown: bool) {
        // SAFETY: the shared state lives as long as self.
        unsafe { (*self.shared).safe_areas.store(shown, Ordering::Relaxed) };
    }

    /// The safe-area guides' colour (RGBA).
    pub fn set_safe_area_color(&self, rgba: [u8; 4]) {
        // SAFETY: the shared state lives as long as self.
        unsafe {
            (*self.shared)
                .safe_area_color
                .store(u32::from_be_bytes(rgba), Ordering::Relaxed)
        };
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
        let shared = self.shared;
        let mut destroyed = false;
        release_if_alive(self.generation, "Display", || {
            destroyed = true;
            // SAFETY: the display is live and ours. Removing the callback
            // first means it can't run while the display is torn down;
            // obs_display_destroy waits for the graphics thread.
            unsafe {
                sys::obs_display_remove_draw_callback(raw, Some(draw_main), shared.cast());
                destroy_native(raw);
                let item = *(*shared)
                    .selection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                sys::obs_sceneitem_release(item.0);
                sys::obs_sceneitem_release(item.1);
                release_shown(*(*shared).source.lock().unwrap_or_else(|e| e.into_inner()));
                sys::obs_canvas_release(
                    *(*shared).canvas.lock().unwrap_or_else(|e| e.into_inner()),
                );
            }
        });
        if destroyed {
            // SAFETY: the callback that shared it is gone.
            drop(unsafe { Box::from_raw(shared) });
        }
    }
}

pub(crate) fn native_window(window: NativeWindow) -> sys::gs_window {
    #[cfg(windows)]
    return sys::gs_window {
        hwnd: window.0 as *mut c_void,
    };
    #[cfg(target_os = "macos")]
    return sys::gs_window {
        view: window.0 as sys::id,
    };
}

/// # Safety
/// As for [`Display::create`].
#[cfg(windows)]
pub(crate) unsafe fn create_native(
    init: &sys::gs_init_data,
    _window: NativeWindow,
    background: u32,
) -> *mut sys::obs_display_t {
    // SAFETY: per the contract.
    unsafe { sys::obs_display_create(init, background) }
}

/// On the main thread: the renderer attaches itself to the view.
///
/// # Safety
/// As for [`Display::create`].
#[cfg(target_os = "macos")]
pub(crate) unsafe fn create_native(
    init: &sys::gs_init_data,
    window: NativeWindow,
    background: u32,
) -> *mut sys::obs_display_t {
    struct Shared<T>(T);
    // SAFETY: used by one thread after the other: this one waits.
    unsafe impl<T> Send for Shared<T> {}
    impl<T> Shared<T> {
        fn get(self) -> T {
            self.0
        }
    }
    let init = Shared(init);
    let made = crate::mac::run_on_main(move || {
        if !crate::window::is_live(window) {
            log::warn!("no display: its view is gone");
            return Shared(std::ptr::null_mut());
        }
        // SAFETY: per the contract, and the view exists until this returns.
        Shared(unsafe { sys::obs_display_create(init.get(), background) })
    });
    made.get()
}

/// # Safety
/// `display` must be live and never used again.
#[cfg(windows)]
pub(crate) unsafe fn destroy_native(display: *mut sys::obs_display_t) {
    // SAFETY: per the contract.
    unsafe { sys::obs_display_destroy(display) };
}

/// On macOS the renderer has the main thread adjust itself to a new size
/// some time later, and doesn't take that back. So this waits until the main
/// thread has nothing left of it to do.
///
/// # Safety
/// As above.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn destroy_native(display: *mut sys::obs_display_t) {
    let display = display as usize;
    // SAFETY: per the contract. Once switched off and out of the graphics
    // context it isn't drawn any more, which is what makes it ask for that.
    unsafe {
        sys::obs_display_set_enabled(display as *mut sys::obs_display_t, false);
        sys::obs_enter_graphics();
        sys::obs_leave_graphics();
    }
    crate::mac::run_on_main(move || {
        // SAFETY: per the contract.
        unsafe { sys::obs_display_destroy(display as *mut sys::obs_display_t) };
    });
}

/// Undoes what [`Display::set_source`] took: showing, then the reference.
///
/// # Safety
/// `source` is null or a reference taken by `set_source`.
unsafe fn release_shown(source: *mut sys::obs_source_t) {
    if !source.is_null() {
        // SAFETY: per the contract.
        unsafe {
            sys::obs_source_dec_showing(source);
            sys::obs_source_release(source);
        }
    }
}

/// Packs an RGB colour the way `obs_display_create` expects it (0xAABBGGRR).
pub(crate) fn display_color(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r)
}

/// Draws the main view into the display, scaled to fit. Runs on libobs'
/// graphics thread with the graphics context entered.
unsafe extern "C" fn draw_main(param: *mut c_void, cx: u32, cy: u32) {
    // SAFETY: param is the shared state, which outlives the callback.
    let shared = unsafe { &*param.cast::<Shared>() };
    // Held until drawing is done, like the source below.
    let Ok(canvas_guard) = shared.canvas.lock() else {
        return;
    };
    let canvas = *canvas_guard;
    let mut ovi = MaybeUninit::<sys::obs_video_info>::zeroed();
    // SAFETY: ovi is writable; libobs fills it when video is initialised.
    // The canvas is live while we hold its lock.
    let known = unsafe {
        if canvas.is_null() {
            sys::obs_get_video_info(ovi.as_mut_ptr())
        } else {
            sys::obs_canvas_get_video_info(canvas, ovi.as_mut_ptr())
        }
    };
    if !known {
        return;
    }
    // SAFETY: the call above returned true, so ovi is initialised.
    let ovi = unsafe { ovi.assume_init() };
    if ovi.base_width == 0 || ovi.base_height == 0 {
        return;
    }
    // Held until drawing is done, so the source can't be released meanwhile.
    let Ok(guard) = shared.source.lock() else {
        return;
    };
    let source = *guard;
    let own = !source.is_null() && shared.own_size.load(Ordering::Relaxed);
    let (bw, bh) = if own {
        // SAFETY: the source is live while we hold the lock.
        unsafe {
            (
                sys::obs_source_get_width(source),
                sys::obs_source_get_height(source),
            )
        }
    } else {
        (ovi.base_width, ovi.base_height)
    };
    if bw == 0 || bh == 0 {
        return;
    }
    let view = if own {
        PreviewView::default()
    } else {
        *shared.view.lock().unwrap_or_else(|e| e.into_inner())
    };
    let placed = view.place((bw, bh), (cx, cy));
    // SAFETY: called by libobs inside the display's render pass, where the
    // graphics context is current and the viewport and projection stacks
    // may be pushed and popped. The source stays live: we hold its lock.
    unsafe {
        sys::gs_viewport_push();
        sys::gs_projection_push();
        sys::gs_ortho(0.0, bw as f32, 0.0, bh as f32, -100.0, 100.0);
        sys::gs_set_viewport(placed.x, placed.y, placed.width, placed.height);
        if own {
            crate::selective::render_revealed(source);
        } else if !source.is_null() {
            sys::obs_source_video_render(source);
        } else if canvas.is_null() {
            sys::obs_render_main_texture();
        } else {
            sys::obs_render_canvas_texture(canvas);
        }
        if !own {
            // One preview pixel in canvas pixels, for line widths.
            let pixel = placed.pixel((bw, bh)) as f32;
            // The whole display in canvas pixels: what sticks out of the
            // canvas is outlined too, and has its handles.
            let (left, top) = placed.to_canvas((0.0, 0.0), (bw, bh));
            let (right, bottom) = placed.to_canvas((f64::from(cx), f64::from(cy)), (bw, bh));
            sys::gs_ortho(
                left as f32,
                right as f32,
                top as f32,
                bottom as f32,
                -100.0,
                100.0,
            );
            sys::gs_set_viewport(0, 0, cx as i32, cy as i32);
            if shared.safe_areas.load(Ordering::Relaxed) {
                let rgba = shared.safe_area_color.load(Ordering::Relaxed).to_be_bytes();
                draw_safe_areas((bw as f32, bh as f32), pixel, rgba);
            }
            if let Ok(selection) = shared.selection.lock()
                && !selection.0.is_null()
            {
                let mut b = item_box(selection.0);
                if !selection.1.is_null() {
                    b = crate::groups::matrix_of(selection.1).boxed(&b);
                }
                draw_selection(&b, (bw as f32, bh as f32), pixel);
            }
        }
        sys::gs_projection_pop();
        sys::gs_viewport_pop();
    }
}

/// Outlines `b` in the accent colour, turned as it is, with a square handle
/// on each corner and edge and a round one that turns it. `canvas` is the
/// canvas' size and `pixel` one preview pixel in canvas pixels.
///
/// # Safety
/// Only inside a display's draw callback (graphics context entered).
unsafe fn draw_selection(b: &ItemBox, canvas: (f32, f32), pixel: f32) {
    let strip = |points: &[(f32, f32)]| {
        // SAFETY: per the function's contract.
        unsafe {
            sys::gs_render_start(true);
            for &(x, y) in points {
                sys::gs_vertex2f(x, y);
            }
            sys::gs_render_stop(sys::GS_TRISTRIP);
        }
    };
    // Along the box's own sides, from its middle.
    let quad = |x0: f32, y0: f32, x1: f32, y1: f32| {
        strip(&[(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|p| b.on_canvas(p)));
    };
    let line = 2.0 * pixel;
    let handle = HANDLE * pixel;
    let (x1, y1) = (b.width / 2.0, b.height / 2.0);
    let (x0, y0) = (-x1, -y1);
    // SAFETY: per the contract; the solid effect is a libobs built-in.
    unsafe {
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_SOLID);
        if effect.is_null() {
            return;
        }
        let color = sys::gs_effect_get_param_by_name(effect, c"color".as_ptr());
        // The accent colour #7C5CFF.
        let accent = sys::vec4 {
            __bindgen_anon_1: sys::vec4__bindgen_ty_1 {
                ptr: [0x7C as f32 / 255.0, 0x5C as f32 / 255.0, 1.0, 1.0],
            },
        };
        sys::gs_effect_set_vec4(color, &accent);
        while sys::gs_effect_loop(effect, c"Solid".as_ptr()) {
            quad(x0 - line, y0 - line, x1 + line, y0);
            quad(x0 - line, y1, x1 + line, y1 + line);
            quad(x0 - line, y0, x0, y1);
            quad(x1, y0, x1 + line, y1);
            // Corners, then the middle of each edge.
            for (cx, cy) in [
                (x0, y0),
                (x1, y0),
                (x0, y1),
                (x1, y1),
                (0.0, y0),
                (0.0, y1),
                (x0, 0.0),
                (x1, 0.0),
            ] {
                quad(cx - handle, cy - handle, cx + handle, cy + handle);
            }
            // The round one, joined to the side it belongs to.
            let (cx, cy) = b.rotate_handle(canvas, pixel);
            let (_, ly) = b.local((cx, cy));
            let side = if ly > y1 { y1 } else { y0 };
            quad(-line / 2.0, side.min(ly), line / 2.0, side.max(ly));
            strip(&disc(cx, cy, 1.25 * handle));
        }
    }
}

/// A disc as a triangle strip.
fn disc(x: f32, y: f32, radius: f32) -> [(f32, f32); 16] {
    const CORNERS: usize = 16;
    // From one side to the other, by turns along both halves.
    std::array::from_fn(|i| {
        let corner = if i % 2 == 1 {
            i.div_ceil(2)
        } else {
            CORNERS - i / 2
        };
        let angle = corner as f32 / CORNERS as f32 * std::f32::consts::TAU;
        (x + radius * angle.cos(), y + radius * angle.sin())
    })
}

/// Draws the safe-area guides of a `canvas`-sized canvas, one preview pixel
/// (`pixel` canvas pixels) thick, in `rgba`, blended over the scene. Uses
/// the same libobs solid effect and immediate-mode vertices as the
/// selection, so there is nothing of our own on the GPU to keep or free.
///
/// # Safety
/// Only inside a display's draw callback (graphics context entered).
unsafe fn draw_safe_areas(canvas: (f32, f32), pixel: f32, [r, g, b, a]: [u8; 4]) {
    let quads = crate::safe_areas::guide_quads(canvas.0, canvas.1, pixel);
    // SAFETY: per the contract; the solid effect is a libobs built-in, and
    // the blend state is pushed and popped around our change.
    unsafe {
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_SOLID);
        if effect.is_null() {
            return;
        }
        let param = sys::gs_effect_get_param_by_name(effect, c"color".as_ptr());
        let channel = |c: u8| f32::from(c) / 255.0;
        let color = sys::vec4 {
            __bindgen_anon_1: sys::vec4__bindgen_ty_1 {
                ptr: [channel(r), channel(g), channel(b), channel(a)],
            },
        };
        sys::gs_effect_set_vec4(param, &color);
        sys::gs_blend_state_push();
        sys::gs_enable_blending(true);
        sys::gs_blend_function(sys::GS_BLEND_SRCALPHA, sys::GS_BLEND_INVSRCALPHA);
        while sys::gs_effect_loop(effect, c"Solid".as_ptr()) {
            // All quads in one draw: two triangles each.
            sys::gs_render_start(true);
            for (x0, y0, x1, y1) in &quads {
                for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y0), (x1, y1), (x0, y1)] {
                    sys::gs_vertex2f(*x, *y);
                }
            }
            sys::gs_render_stop(sys::GS_TRIS);
        }
        sys::gs_blend_state_pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the whole canvas goes.
    fn letterbox(base: (u32, u32), area: (u32, u32)) -> (i32, i32, i32, i32) {
        let placed = PreviewView::default().place(base, area);
        (placed.x, placed.y, placed.width, placed.height)
    }

    #[test]
    fn letterbox_fits_and_centres() {
        assert_eq!(letterbox((1920, 1080), (1920, 1080)), (0, 0, 1920, 1080));
        // Wider area: bars left and right.
        assert_eq!(letterbox((1920, 1080), (1000, 360)), (180, 0, 640, 360));
        // Taller area: bars top and bottom.
        assert_eq!(letterbox((1920, 1080), (640, 500)), (0, 70, 640, 360));
        assert_eq!(letterbox((1920, 1080), (0, 0)), (0, 0, 0, 0));
    }

    /// Projectors: a canvas on whole monitors of other shapes, and a
    /// source at its own size.
    #[test]
    fn letterbox_on_projector_monitors() {
        // Ultrawide: bars left and right.
        assert_eq!(letterbox((1920, 1080), (3440, 1440)), (440, 0, 2560, 1440));
        // Portrait: bars top and bottom.
        assert_eq!(letterbox((1920, 1080), (1080, 1920)), (0, 656, 1080, 608));
        // Same shape, bigger: fills the monitor.
        assert_eq!(letterbox((1920, 1080), (3840, 2160)), (0, 0, 3840, 2160));
        // A 4:3 camera on a 16:9 monitor.
        assert_eq!(letterbox((640, 480), (1920, 1080)), (240, 0, 1440, 1080));
        // A source without a size yet doesn't divide by zero.
        let (_, _, w, h) = letterbox((0, 0), (1920, 1080));
        assert!(w >= 0 && h >= 0);
    }

    #[test]
    fn a_disc_is_one_strip_without_gaps() {
        let points = disc(100.0, 50.0, 10.0);
        // Every triangle turns the same way (each other one is reversed in
        // a strip), and together they have a disc's area.
        let mut area = 0.0;
        for (i, t) in points.windows(3).enumerate() {
            let (a, b, c) = (t[0], t[1], t[2]);
            let twice = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
            let twice = if i % 2 == 0 { twice } else { -twice };
            assert!(twice > 0.0, "triangle {i}");
            area += twice / 2.0;
        }
        assert!((area - 306.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn colour_is_abgr() {
        assert_eq!(display_color(0x0E, 0x0F, 0x12), 0xFF12_0F0E);
    }
}
