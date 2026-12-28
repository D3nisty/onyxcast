//! Background removal without a green screen (`docs/concept.md` §5.8): a
//! video filter that finds the person in a camera's picture and makes the
//! rest transparent or blurs it.
//!
//! - The graphics thread shrinks the picture on the GPU, copies it to a
//!   staging surface and reads it a frame later, when it is there.
//! - A worker thread of the filter finds the person (`net.rs`) and fits the
//!   mask to the picture's edges (`mask.rs`). It runs below normal priority
//!   and sleeps when there is nothing to do.
//! - The graphics thread draws every frame with the newest mask
//!   (`background.effect`). It never waits for the worker: when that is
//!   slow, the masks are older.
//!
//! Until there is a mask the whole picture counts as background, so the
//! room never shows for a moment. libobs doesn't render a filter that is
//! off or whose source isn't shown, so nothing happens then.

mod mask;
mod net;

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use onyxcast_obs_sys as sys;

use crate::Context;
use mask::{Pace, Segmenter, View};

/// The filter's type id; saved in scene collections.
pub const BACKGROUND_FILTER: &str = "onyxcast_background_removal";

/// A break this long in the rendering (the source was hidden) makes the
/// masks from before it useless.
const BREAK_NS: u64 = 500_000_000;
/// Pictures on their way back from the GPU at most.
const STAGES: usize = 3;
/// The blur works on a picture at most this wide; the blur hides that.
const BLUR_WIDTH: u32 = 320;

// The settings' names, as saved in scene collections.
const MODE: &CStr = c"mode";
const REMOVE: &CStr = c"remove";
const BLUR: &CStr = c"blur";
const STRENGTH: &CStr = c"blur_strength";
const THRESHOLD: &CStr = c"threshold";
const SOFTNESS: &CStr = c"softness";
const SMOOTHING: &CStr = c"smoothing";
const RATE: &CStr = c"rate";

/// The filter's texts in the UI's language.
#[derive(Debug, Clone, Copy)]
pub struct BackgroundTexts<'a> {
    pub name: &'a str,
    pub mode: &'a str,
    pub remove: &'a str,
    pub blur: &'a str,
    pub strength: &'a str,
    pub threshold: &'a str,
    pub softness: &'a str,
    pub smoothing: &'a str,
    pub rate: &'a str,
    /// What the filter does, below its settings.
    pub info: &'a str,
}

/// [`BackgroundTexts`] for libobs.
struct Texts {
    name: CString,
    mode: CString,
    remove: CString,
    blur: CString,
    strength: CString,
    threshold: CString,
    softness: CString,
    smoothing: CString,
    rate: CString,
    info: CString,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    blur: bool,
    /// All in percent.
    strength: f32,
    threshold: f32,
    softness: f32,
    smoothing: f32,
    /// Masks per second.
    rate: u32,
}

impl Settings {
    /// Reads them from the settings object libobs passes in.
    ///
    /// # Safety
    /// `data` is live for the call.
    unsafe fn read(data: *mut sys::obs_data_t) -> Self {
        // SAFETY: `data` is live, the names are NUL-terminated; libobs owns
        // the string it returns, compared before the call returns.
        unsafe {
            let percent = |name: &CStr| {
                let value = sys::obs_data_get_int(data, name.as_ptr());
                value.clamp(0, 100) as f32
            };
            let mode = sys::obs_data_get_string(data, MODE.as_ptr());
            Self {
                blur: !mode.is_null() && CStr::from_ptr(mode) == BLUR,
                strength: percent(STRENGTH),
                threshold: percent(THRESHOLD),
                softness: percent(SOFTNESS),
                smoothing: percent(SMOOTHING),
                rate: sys::obs_data_get_int(data, RATE.as_ptr()).clamp(5, 60) as u32,
            }
        }
    }
}

// --- The worker --------------------------------------------------------------------

/// A small picture to find the person in.
struct Job {
    view: View,
    /// Of the view's size, RGBA.
    rgba: Vec<u8>,
    /// When it was taken (ns).
    time: u64,
    smoothing: f32,
    /// Not a continuation of the picture before.
    first: bool,
}

/// A mask as [`mask::Fitting`] describes it.
struct Mask {
    view: View,
    fit: Vec<[u16; 4]>,
    /// The break in the rendering it was made after (see [`Gpu::breaks`]).
    after: u32,
}

#[derive(Default)]
struct Desk {
    /// The newest picture, with the count of breaks before it.
    job: Option<(Job, u32)>,
    mask: Option<Mask>,
    stop: bool,
    /// Masks made and the time that took (s), for the log.
    made: u32,
    spent: f64,
}

/// What the graphics thread and the worker share.
#[derive(Default)]
struct Shared {
    desk: Mutex<Desk>,
    wake: Condvar,
}

impl Shared {
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The worker's life: waits for pictures until told to stop.
    fn work(&self) {
        below_normal_priority();
        let mut segmenter: Option<Segmenter> = None;
        loop {
            let (job, after) = {
                let mut desk = self.desk();
                loop {
                    if desk.stop {
                        return;
                    }
                    if let Some(job) = desk.job.take() {
                        break job;
                    }
                    desk = self.wake.wait(desk).unwrap_or_else(PoisonError::into_inner);
                }
            };
            let started = Instant::now();
            if segmenter.as_ref().map(Segmenter::view) != Some(job.view) {
                segmenter = match Segmenter::new(job.view) {
                    Ok(new) => Some(new),
                    Err(why) => {
                        log::error!("background removal doesn't work: {why}");
                        return;
                    }
                };
            }
            let Some(segmenter) = &mut segmenter else {
                return;
            };
            if job.first {
                segmenter.forget();
            }
            let fit = segmenter.segment(&job.rgba, job.time, job.smoothing);
            let mask = Mask {
                view: job.view,
                fit: fit.to_vec(),
                after,
            };
            let mut desk = self.desk();
            desk.mask = Some(mask);
            desk.made += 1;
            desk.spent += started.elapsed().as_secs_f64();
        }
    }
}

#[cfg(target_os = "macos")]
fn below_normal_priority() {
    // SAFETY: only concerns this very thread.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
}

#[cfg(windows)]
fn below_normal_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: a pseudo handle to this very thread, always valid.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

// --- The GPU side ------------------------------------------------------------------

/// The shader and its parameters. The parameters belong to the effect.
struct Effect {
    raw: *mut sys::gs_effect_t,
    guide: *mut sys::gs_eparam_t,
    mask: *mut sys::gs_eparam_t,
    behind: *mut sys::gs_eparam_t,
    texel: *mut sys::gs_eparam_t,
    edge: *mut sys::gs_eparam_t,
}

impl Effect {
    /// Compiles it. In the graphics context.
    unsafe fn new() -> Option<Self> {
        let code = cstring(include_str!("background.effect"));
        let mut error: *mut c_char = std::ptr::null_mut();
        // SAFETY: in the graphics context; the strings are NUL-terminated;
        // libobs allocates the error text, freed here.
        unsafe {
            let name = c"onyxcast background.effect";
            let raw = sys::gs_effect_create(code.as_ptr(), name.as_ptr(), &mut error);
            if !error.is_null() {
                let text = CStr::from_ptr(error).to_string_lossy();
                log::error!("the background removal shader: {text}");
                sys::bfree(error.cast());
            }
            if raw.is_null() {
                return None;
            }
            let param = |name: &CStr| sys::gs_effect_get_param_by_name(raw, name.as_ptr());
            Some(Self {
                raw,
                guide: param(c"guide"),
                mask: param(c"mask"),
                behind: param(c"behind"),
                texel: param(c"texel"),
                edge: param(c"edge"),
            })
        }
    }

    /// Draws `texture`'s rectangle, `size` large, with a technique. In the
    /// graphics context, with the parameters set.
    unsafe fn draw(&self, technique: &CStr, texture: *mut sys::gs_texture_t, size: (u32, u32)) {
        // SAFETY: the caller's; the loop ends after the technique's passes.
        unsafe {
            while sys::gs_effect_loop(self.raw, technique.as_ptr()) {
                sys::gs_draw_sprite(texture, 0, size.0, size.1);
            }
        }
    }
}

fn vec2(x: f32, y: f32) -> sys::vec2 {
    sys::vec2 {
        __bindgen_anon_1: sys::vec2__bindgen_ty_1 { ptr: [x, y] },
    }
}

/// A copy of the small picture on its way back from the GPU.
struct Staged {
    surface: usize,
    view: View,
    /// The frame it was copied in and its time (ns).
    frame: u64,
    time: u64,
}

/// What the filter keeps on the GPU. Everything is made on the first frame
/// that needs it, used on the graphics thread and freed in [`Gpu::free`].
struct Gpu {
    effect: Option<Effect>,
    /// The source at its full size, its small copy, and the background
    /// being blurred back and forth.
    picture: *mut sys::gs_texrender_t,
    small: *mut sys::gs_texrender_t,
    behind: [*mut sys::gs_texrender_t; 2],
    stages: [*mut sys::gs_stagesurf_t; STAGES],
    stages_view: View,
    staged: VecDeque<Staged>,
    mask: *mut sys::gs_texture_t,
    mask_view: View,
    /// The mask on the GPU belongs to what is shown now.
    mask_valid: bool,
    /// One pixel of "all background".
    nobody: *mut sys::gs_texture_t,

    /// The frame that was drawn last and how many there were.
    now: u64,
    frame: u64,
    /// When a small copy was made last.
    copied: Option<u64>,
    /// How often the rendering paused; masks from before don't count.
    breaks: u32,
    pace: Pace,
    /// Time spent reading back (ms) and how often, for the log.
    read_ms: f64,
    reads: u32,
    /// The shader doesn't compile.
    broken: bool,
    worker: Option<JoinHandle<()>>,
}

impl Default for Gpu {
    fn default() -> Self {
        Self {
            effect: None,
            picture: std::ptr::null_mut(),
            small: std::ptr::null_mut(),
            behind: [std::ptr::null_mut(); 2],
            stages: [std::ptr::null_mut(); STAGES],
            stages_view: View::Wide,
            staged: VecDeque::new(),
            mask: std::ptr::null_mut(),
            mask_view: View::Wide,
            mask_valid: false,
            nobody: std::ptr::null_mut(),
            now: 0,
            frame: 0,
            copied: None,
            breaks: 0,
            pace: Pace::default(),
            read_ms: 0.0,
            reads: 0,
            broken: false,
            worker: None,
        }
    }
}

impl Gpu {
    /// Draws one frame of the filter. In the graphics context.
    unsafe fn render(
        &mut self,
        filter: *mut sys::obs_source_t,
        settings: &Settings,
        shared: &Arc<Shared>,
    ) {
        // SAFETY: the filter is being rendered, so it, its source and what
        // it is applied to are live, and this is the graphics thread.
        unsafe {
            let target = sys::obs_filter_get_target(filter);
            let parent = sys::obs_filter_get_parent(filter);
            if target.is_null() || parent.is_null() {
                return;
            }
            let size = (
                sys::obs_source_get_base_width(target),
                sys::obs_source_get_base_height(target),
            );
            if size.0 == 0 || size.1 == 0 || self.broken {
                // Rather nothing than the room behind the person.
                return;
            }
            if self.effect.is_none() {
                self.effect = Effect::new();
                self.broken = self.effect.is_none();
                if self.broken {
                    return;
                }
            }

            // The same source can be drawn several times in one frame
            // (preview, program, several scenes): the work is done once.
            let now = sys::obs_get_video_frame_time();
            if now != self.now || self.picture.is_null() {
                if now.saturating_sub(self.now) > BREAK_NS {
                    self.breaks = self.breaks.wrapping_add(1);
                    self.mask_valid = false;
                    self.staged.clear();
                    self.copied = None;
                }
                self.now = now;
                self.frame += 1;
                self.take_picture(target, parent, size);
                // Before reading back, which gives the worker something to do.
                self.copy_small(size, settings, shared);
                self.read_back(settings, shared);
                self.take_mask(shared);
            }

            let picture = sys::gs_texrender_get_texture(self.picture);
            if picture.is_null() || (!self.mask_valid && !settings.blur) {
                return;
            }
            self.draw(picture, size, settings);
        }
    }

    /// Renders the source (with the filters before this one) into
    /// `picture`.
    unsafe fn take_picture(
        &mut self,
        target: *mut sys::obs_source_t,
        parent: *mut sys::obs_source_t,
        size: (u32, u32),
    ) {
        // SAFETY: as in `render`. The same steps as libobs' own
        // obs_source_process_filter_begin.
        unsafe {
            if self.picture.is_null() {
                self.picture = sys::gs_texrender_create(sys::GS_RGBA, sys::GS_ZS_NONE);
            }
            let flags = sys::obs_source_get_output_flags(parent);
            let plain = flags & (sys::OBS_SOURCE_CUSTOM_DRAW | sys::OBS_SOURCE_ASYNC) == 0;
            sys::gs_texrender_reset(self.picture);
            if sys::gs_texrender_begin(self.picture, size.0, size.1) {
                sys::gs_blend_state_push();
                sys::gs_blend_function_separate(
                    sys::GS_BLEND_SRCALPHA,
                    sys::GS_BLEND_INVSRCALPHA,
                    sys::GS_BLEND_ONE,
                    sys::GS_BLEND_INVSRCALPHA,
                );
                let clear = sys::vec4 {
                    __bindgen_anon_1: sys::vec4__bindgen_ty_1 { ptr: [0.0; 4] },
                };
                sys::gs_clear(sys::GS_CLEAR_COLOR, &clear, 0.0, 0);
                sys::gs_ortho(0.0, size.0 as f32, 0.0, size.1 as f32, -100.0, 100.0);
                if target == parent && plain {
                    sys::obs_source_default_render(target);
                } else {
                    sys::obs_source_video_render(target);
                }
                sys::gs_blend_state_pop();
                sys::gs_texrender_end(self.picture);
            }
        }
    }

    /// Hands the oldest small picture to the worker once the GPU has
    /// surely finished copying it.
    unsafe fn read_back(&mut self, settings: &Settings, shared: &Arc<Shared>) {
        let ready = |s: &Staged| self.frame >= s.frame + self.pace.frames();
        if !self.staged.front().is_some_and(ready) {
            return;
        }
        let Some(staged) = self.staged.pop_front() else {
            return;
        };
        let (width, height) = staged.view.size();
        let row = width as usize * 4;
        let mut rgba = Vec::with_capacity(row * height as usize);
        let started = Instant::now();
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut linesize = 0u32;
        // SAFETY: on the graphics thread; the surface is live and has the
        // view's size, so while it is mapped `data` holds `height` rows,
        // `linesize` bytes apart and at least `row` long.
        unsafe {
            let surface = self.stages[staged.surface];
            if !sys::gs_stagesurface_map(surface, &mut data, &mut linesize) || data.is_null() {
                return;
            }
            for y in 0..height as usize {
                let from = data.add(y * linesize as usize);
                rgba.extend_from_slice(std::slice::from_raw_parts(from, row));
            }
            sys::gs_stagesurface_unmap(surface);
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.pace.took(ms as f32);
        self.read_ms += ms;
        self.reads += 1;

        let first = !self.mask_valid;
        let job = Job {
            view: staged.view,
            rgba,
            time: staged.time,
            smoothing: settings.smoothing / 100.0,
            first,
        };
        shared.desk().job = Some((job, self.breaks));
        shared.wake.notify_one();
        if self.worker.is_none() {
            let shared = shared.clone();
            let worker = std::thread::Builder::new()
                .name("background removal".into())
                .spawn(move || shared.work());
            match worker {
                Ok(worker) => self.worker = Some(worker),
                Err(err) => log::error!("no thread for background removal: {err}"),
            }
        }
    }

    /// Shrinks the picture for the model and starts copying it to the CPU,
    /// as often as the settings ask, unless the worker is behind.
    unsafe fn copy_small(&mut self, size: (u32, u32), settings: &Settings, shared: &Shared) {
        // A little early is on time: frame times never divide evenly.
        let due = self.copied.is_none_or(|copied| {
            self.now + 2_000_000 >= copied + 1_000_000_000 / u64::from(settings.rate)
        });
        if !due || shared.desk().job.is_some() {
            return;
        }
        let Some(effect) = &self.effect else {
            return;
        };
        let view = View::of(size.0, size.1);
        let (width, height) = view.size();
        // SAFETY: on the graphics thread; what is made here is kept in self
        // and freed in `free`. The surface and the small picture have the
        // same size and format.
        unsafe {
            if self.stages_view != view || self.stages[0].is_null() {
                self.staged.clear();
                for stage in &mut self.stages {
                    if !stage.is_null() {
                        sys::gs_stagesurface_destroy(*stage);
                    }
                    *stage = sys::gs_stagesurface_create(width, height, sys::GS_RGBA);
                }
                self.stages_view = view;
            }
            let free = (0..STAGES).find(|i| self.staged.iter().all(|s| s.surface != *i));
            let Some(surface) = free.filter(|i| !self.stages[*i].is_null()) else {
                return;
            };
            let picture = sys::gs_texrender_get_texture(self.picture);
            if self.small.is_null() {
                self.small = sys::gs_texrender_create(sys::GS_RGBA, sys::GS_ZS_NONE);
            }
            // The model wants the colours as stored, not linear light.
            let srgb = sys::gs_framebuffer_srgb_enabled();
            sys::gs_enable_framebuffer_srgb(false);
            sys::gs_effect_set_texture(effect.guide, picture);
            let texel = vec2(0.25 / width as f32, 0.25 / height as f32);
            sys::gs_effect_set_vec2(effect.texel, &texel);
            let drawn = draw_into(self.small, (width, height), || {
                effect.draw(c"Shrink", picture, (width, height));
            });
            sys::gs_enable_framebuffer_srgb(srgb);
            if !drawn {
                return;
            }
            sys::gs_stage_texture(
                self.stages[surface],
                sys::gs_texrender_get_texture(self.small),
            );
            self.staged.push_back(Staged {
                surface,
                view,
                frame: self.frame,
                time: self.now,
            });
            self.copied = Some(self.now);
        }
    }

    /// Uploads the newest mask, if there is a new one.
    unsafe fn take_mask(&mut self, shared: &Shared) {
        let Some(new) = shared.desk().mask.take() else {
            return;
        };
        if new.after != self.breaks {
            return;
        }
        let (width, height) = new.view.size();
        if new.fit.len() != (width * height) as usize {
            return;
        }
        let data = new.fit.as_ptr().cast::<u8>();
        // SAFETY: on the graphics thread; `data` holds `height` tight rows
        // of `width` pixels with four 16-bit numbers each.
        unsafe {
            if self.mask.is_null() || self.mask_view != new.view {
                if !self.mask.is_null() {
                    sys::gs_texture_destroy(self.mask);
                }
                let mut planes = [data];
                self.mask = sys::gs_texture_create(
                    width,
                    height,
                    sys::GS_RGBA16F,
                    1,
                    planes.as_mut_ptr(),
                    sys::GS_DYNAMIC,
                );
                self.mask_view = new.view;
            } else {
                sys::gs_texture_set_image(self.mask, data, width * 8, false);
            }
        }
        self.mask_valid = !self.mask.is_null();
    }

    /// Draws the picture without its background, or with it blurred.
    unsafe fn draw(
        &mut self,
        picture: *mut sys::gs_texture_t,
        size: (u32, u32),
        settings: &Settings,
    ) {
        let Some(effect) = &self.effect else {
            return;
        };
        // SAFETY: on the graphics thread with live textures; what is made
        // here is kept in self and freed in `free`.
        unsafe {
            // Blending in linear light, as libobs does for every filter that
            // says OBS_SOURCE_SRGB.
            let set_picture = || {
                sys::gs_effect_set_texture(effect.guide, picture);
                let (low, high) = mask::edge(settings.threshold, settings.softness);
                sys::gs_effect_set_vec2(effect.edge, &vec2(low, high));
            };
            let mask = if self.mask_valid {
                self.mask
            } else {
                if self.nobody.is_null() {
                    let nothing = [0u8; 8];
                    let mut planes = [nothing.as_ptr()];
                    let format = sys::GS_RGBA16F;
                    self.nobody = sys::gs_texture_create(1, 1, format, 1, planes.as_mut_ptr(), 0);
                }
                self.nobody
            };

            let technique = if settings.blur {
                for behind in &mut self.behind {
                    if behind.is_null() {
                        *behind = sys::gs_texrender_create(sys::GS_RGBA16F, sys::GS_ZS_NONE);
                    }
                }
                let [first, second] = self.behind;
                let (small, step) = blur_steps(size, settings.strength);
                set_picture();
                sys::gs_effect_set_texture(effect.mask, mask);
                let mut drawn = draw_into(first, small, || effect.draw(c"Behind", picture, small));
                for (from, to, way) in [
                    (first, second, vec2(step.0, 0.0)),
                    (second, first, vec2(0.0, step.1)),
                ] {
                    let from = sys::gs_texrender_get_texture(from);
                    sys::gs_effect_set_texture(effect.behind, from);
                    sys::gs_effect_set_vec2(effect.texel, &way);
                    drawn &= draw_into(to, small, || effect.draw(c"Blur", from, small));
                }
                if !drawn {
                    return;
                }
                sys::gs_effect_set_texture(effect.behind, sys::gs_texrender_get_texture(first));
                c"Replace"
            } else {
                c"Remove"
            };

            // A technique forgets its parameters when it ends.
            set_picture();
            sys::gs_effect_set_texture(effect.mask, mask);
            let srgb = sys::gs_framebuffer_srgb_enabled();
            sys::gs_enable_framebuffer_srgb(true);
            sys::gs_blend_state_push();
            sys::gs_blend_function(sys::GS_BLEND_ONE, sys::GS_BLEND_INVSRCALPHA);
            effect.draw(technique, picture, size);
            sys::gs_blend_state_pop();
            sys::gs_enable_framebuffer_srgb(srgb);
        }
    }

    /// Frees what is on the GPU. The graphics context is entered here.
    fn free(&mut self) {
        // SAFETY: libobs runs (the filter is being destroyed) and nothing
        // draws with this filter any more; each object was made by this
        // filter and is freed once, as self is emptied.
        unsafe {
            sys::obs_enter_graphics();
            let gone = std::mem::take(self);
            for render in [gone.picture, gone.small, gone.behind[0], gone.behind[1]] {
                if !render.is_null() {
                    sys::gs_texrender_destroy(render);
                }
            }
            for stage in gone.stages {
                if !stage.is_null() {
                    sys::gs_stagesurface_destroy(stage);
                }
            }
            for texture in [gone.mask, gone.nobody] {
                if !texture.is_null() {
                    sys::gs_texture_destroy(texture);
                }
            }
            if let Some(effect) = gone.effect {
                sys::gs_effect_destroy(effect.raw);
            }
            sys::obs_leave_graphics();
        }
    }
}

/// Lets `draw` fill `render`, made `size` large. In the graphics context.
unsafe fn draw_into(
    render: *mut sys::gs_texrender_t,
    size: (u32, u32),
    draw: impl FnOnce(),
) -> bool {
    // SAFETY: the caller's; every begin has its end.
    unsafe {
        sys::gs_texrender_reset(render);
        if !sys::gs_texrender_begin(render, size.0, size.1) {
            return false;
        }
        sys::gs_ortho(0.0, size.0 as f32, 0.0, size.1 as f32, -100.0, 100.0);
        sys::gs_blend_state_push();
        sys::gs_blend_function(sys::GS_BLEND_ONE, sys::GS_BLEND_ZERO);
        draw();
        sys::gs_blend_state_pop();
        sys::gs_texrender_end(render);
    }
    true
}

/// How large the picture to blur is, and how far apart the blur's samples
/// are in it, as parts of its width and height.
fn blur_steps((width, height): (u32, u32), strength: f32) -> ((u32, u32), (f32, f32)) {
    let part = width.div_ceil(BLUR_WIDTH).max(1);
    let small = ((width / part).max(1), (height / part).max(1));
    // The strongest blur spreads by 4 % of the longer side; the shader's
    // samples are a sixth of that apart.
    let spread = 0.002 + strength.clamp(0.0, 100.0) / 100.0 * 0.038;
    let longer = width.max(height) as f32;
    let step = spread / 6.0 * longer;
    (small, (step / width as f32, step / height as f32))
}

// --- The filter type ---------------------------------------------------------------

/// One filter (`data` in the callbacks), only used shared.
struct Instance {
    source: *mut sys::obs_source_t,
    settings: Mutex<Settings>,
    shared: Arc<Shared>,
    gpu: Mutex<Gpu>,
}

impl Context {
    /// Registers the background removal filter with its texts. Do it before
    /// a scene collection is loaded.
    pub fn register_background_filter(&self, texts: &BackgroundTexts<'_>) {
        // libobs is running while `self` lives.
        set_texts(texts);
        register();
    }

    /// Changes the filter's texts, after the UI's language did.
    pub fn set_background_texts(&self, texts: &BackgroundTexts<'_>) {
        set_texts(texts);
    }
}

/// The texts in use. libobs keeps the pointers it gets, so texts are never
/// freed: a language change leaves the old ones behind.
static TEXTS: AtomicPtr<Texts> = AtomicPtr::new(std::ptr::null_mut());

fn texts() -> Option<&'static Texts> {
    // SAFETY: null or a leaked box from `set_texts`, never changed or freed.
    unsafe { TEXTS.load(Ordering::Acquire).as_ref() }
}

fn set_texts(texts: &BackgroundTexts<'_>) {
    let texts = Box::leak(Box::new(Texts {
        name: cstring(texts.name),
        mode: cstring(texts.mode),
        remove: cstring(texts.remove),
        blur: cstring(texts.blur),
        strength: cstring(texts.strength),
        threshold: cstring(texts.threshold),
        softness: cstring(texts.softness),
        smoothing: cstring(texts.smoothing),
        rate: cstring(texts.rate),
        info: cstring(texts.info),
    }));
    TEXTS.store(texts, Ordering::Release);
}

fn register() {
    let id = Box::leak(cstring(BACKGROUND_FILTER).into_boxed_c_str());
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        type_: sys::OBS_SOURCE_TYPE_FILTER,
        output_flags: sys::OBS_SOURCE_VIDEO | sys::OBS_SOURCE_SRGB,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_properties2: Some(get_properties),
        get_defaults2: Some(get_defaults),
        update: Some(update),
        video_render: Some(video_render),
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is copied.
    // The id is leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    texts().map_or(c"Background removal".as_ptr(), |t| t.name.as_ptr())
}

unsafe extern "C" fn get_defaults(_type_data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: settings is live for the call.
    unsafe {
        sys::obs_data_set_default_string(settings, MODE.as_ptr(), REMOVE.as_ptr());
        for (name, value) in [
            (STRENGTH, 50),
            (THRESHOLD, 50),
            (SOFTNESS, 40),
            (SMOOTHING, 50),
            (RATE, 30),
        ] {
            sys::obs_data_set_default_int(settings, name.as_ptr(), value);
        }
    }
}

unsafe extern "C" fn get_properties(
    _data: *mut c_void,
    _type_data: *mut c_void,
) -> *mut sys::obs_properties_t {
    let Some(texts) = texts() else {
        return std::ptr::null_mut();
    };
    // SAFETY: libobs takes the new properties; the texts are never freed.
    unsafe {
        let props = sys::obs_properties_create();
        let mode = sys::obs_properties_add_list(
            props,
            MODE.as_ptr(),
            texts.mode.as_ptr(),
            sys::OBS_COMBO_TYPE_LIST,
            sys::OBS_COMBO_FORMAT_STRING,
        );
        sys::obs_property_list_add_string(mode, texts.remove.as_ptr(), REMOVE.as_ptr());
        sys::obs_property_list_add_string(mode, texts.blur.as_ptr(), BLUR.as_ptr());
        sys::obs_property_set_modified_callback(mode, Some(mode_changed));
        for (name, label, min, max, suffix) in [
            (STRENGTH, &texts.strength, 1, 100, c" %"),
            (THRESHOLD, &texts.threshold, 5, 95, c" %"),
            (SOFTNESS, &texts.softness, 0, 100, c" %"),
            (SMOOTHING, &texts.smoothing, 0, 100, c" %"),
            (RATE, &texts.rate, 5, 60, c""),
        ] {
            let (name, label) = (name.as_ptr(), label.as_ptr());
            let slider = sys::obs_properties_add_int_slider(props, name, label, min, max, 1);
            sys::obs_property_int_set_suffix(slider, suffix.as_ptr());
        }
        let info = texts.info.as_ptr();
        sys::obs_properties_add_text(props, c"info".as_ptr(), info, sys::OBS_TEXT_INFO);
        props
    }
}

/// Shows the blur's strength only while it is in use.
unsafe extern "C" fn mode_changed(
    props: *mut sys::obs_properties_t,
    _property: *mut sys::obs_property_t,
    settings: *mut sys::obs_data_t,
) -> bool {
    // SAFETY: both are live for the call.
    unsafe {
        let blur = Settings::read(settings).blur;
        let strength = sys::obs_properties_get(props, STRENGTH.as_ptr());
        sys::obs_property_set_visible(strength, blur);
    }
    true
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        source,
        // SAFETY: settings is live for the call.
        settings: Mutex::new(unsafe { Settings::read(settings) }),
        shared: Arc::default(),
        gpu: Mutex::default(),
    });
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once,
    // after its last render.
    let instance = unsafe { Box::from_raw(data.cast::<Instance>()) };
    let gpu = instance.gpu.into_inner();
    let mut gpu = gpu.unwrap_or_else(PoisonError::into_inner);
    {
        let mut desk = instance.shared.desk();
        desk.stop = true;
        if desk.made > 0 && gpu.reads > 0 {
            log::debug!(
                "background removal: {} masks, {:.1} ms each on the worker, {:.2} ms to read back",
                desk.made,
                desk.spent * 1000.0 / f64::from(desk.made),
                gpu.read_ms / f64::from(gpu.reads),
            );
        }
    }
    instance.shared.wake.notify_one();
    // At most the mask being made: a few milliseconds.
    if let Some(worker) = gpu.worker.take()
        && worker.join().is_err()
    {
        log::error!("the background removal thread panicked");
    }
    gpu.free();
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared; settings is live for the call.
    unsafe {
        let instance = &*data.cast::<Instance>();
        let settings = Settings::read(settings);
        *(instance.settings.lock()).unwrap_or_else(PoisonError::into_inner) = settings;
    }
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut sys::gs_effect_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let settings = *(instance.settings.lock()).unwrap_or_else(PoisonError::into_inner);
    // Never held while waiting: only this thread takes it.
    let Ok(mut gpu) = instance.gpu.try_lock() else {
        return;
    };
    // SAFETY: libobs calls this on the graphics thread, in the graphics
    // context, with the filter live.
    unsafe { gpu.render(instance.source, &settings, &instance.shared) };
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

#[cfg(test)]
mod tests;
