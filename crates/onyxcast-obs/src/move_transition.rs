//! The Move transition (`docs/concept.md` §5.9): sources that are in both
//! scenes glide from their old place, size, crop and rotation to the new
//! ones; the others fade, or slide over the nearest canvas edge.
//!
//! A libobs transition source like Fade. For each frame it reads the
//! visible items of both scenes, plans the way (`move_plan.rs`) and draws
//! every item itself where it is at that moment, the way libobs draws scene
//! items (scale filter, blending mode, linear light). What fades or is
//! cropped goes through a texture first. Nothing of a scene is kept between
//! frames, so editing, deleting or resizing things during a transition is
//! fine.
//!
//! libobs renders both scenes before it asks for a frame, as it does for
//! every transition. That is needed here too: it brings the items'
//! transforms up to date (a source that changed its size, a scene that was
//! never shown). It also gives us the scenes as pictures, for the cases
//! where items can't be drawn one by one: a scene with filters of its own,
//! or something that isn't a scene. Those fade as a whole.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

use crate::Context;
use crate::move_plan::{
    Easing, How, Item, Look, Motion, Plan, Pose, Single, Snapshot, Step, Style, bounds_crop,
};

/// The transition's type id.
pub const MOVE_TRANSITION: &str = "onyxcast_move_transition";

const EASING: &CStr = c"easing";
const LEAVE: &CStr = c"leave";
const ENTER: &CStr = c"enter";

/// The transition's texts, in the UI's language.
#[derive(Debug, Clone, Copy)]
pub struct MoveTransitionTexts<'a> {
    /// The type's name.
    pub name: &'a str,
    pub easing: &'a str,
    pub ease_in_out: &'a str,
    pub ease_out: &'a str,
    pub ease_in: &'a str,
    pub linear: &'a str,
    pub overshoot: &'a str,
    /// The setting for sources that are only in the scene being left.
    pub leave: &'a str,
    /// The setting for sources that are only in the scene being shown.
    pub enter: &'a str,
    pub fade: &'a str,
    pub slide: &'a str,
}

struct Texts {
    name: CString,
    easing: CString,
    easings: [CString; Easing::ALL.len()],
    leave: CString,
    enter: CString,
    singles: [CString; Single::ALL.len()],
}

/// The texts in use. libobs keeps the pointers `get_name` returns, so texts
/// are never freed: a language change leaves the old ones behind.
static TEXTS: AtomicPtr<Texts> = AtomicPtr::new(std::ptr::null_mut());

fn texts() -> Option<&'static Texts> {
    // SAFETY: null or a leaked box from `set_texts`, never changed or freed.
    unsafe { TEXTS.load(Ordering::Acquire).as_ref() }
}

pub(crate) fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

fn set_texts(t: &MoveTransitionTexts<'_>) {
    let easings = Easing::ALL.map(|e| match e {
        Easing::InOut => t.ease_in_out,
        Easing::Out => t.ease_out,
        Easing::In => t.ease_in,
        Easing::Linear => t.linear,
        Easing::Overshoot => t.overshoot,
    });
    let singles = Single::ALL.map(|s| match s {
        Single::Fade => t.fade,
        Single::Slide => t.slide,
    });
    let texts = Box::leak(Box::new(Texts {
        name: cstring(t.name),
        easing: cstring(t.easing),
        easings: easings.map(cstring),
        leave: cstring(t.leave),
        enter: cstring(t.enter),
        singles: singles.map(cstring),
    }));
    TEXTS.store(texts, Ordering::Release);
}

impl Context {
    /// Registers the Move transition. Do it before a collection is loaded.
    pub fn register_move_transition(&self, texts: &MoveTransitionTexts<'_>) {
        set_texts(texts);
        // libobs is running while `self` lives.
        register();
    }

    /// Changes the Move transition's texts, after the UI's language did.
    pub fn set_move_transition_texts(&self, texts: &MoveTransitionTexts<'_>) {
        set_texts(texts);
    }
}

fn register() {
    // libobs keeps a pointer to the id: it lives as long as the program.
    let id = Box::leak(cstring(MOVE_TRANSITION).into_boxed_c_str());
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        type_: sys::OBS_SOURCE_TYPE_TRANSITION,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_properties: Some(get_properties),
        get_defaults: Some(get_defaults),
        update: Some(update),
        video_tick: Some(video_tick),
        video_render: Some(video_render),
        audio_render: Some(audio_render),
        video_get_color_space: Some(color_space),
        transition_start: Some(transition_start),
        transition_stop: Some(transition_stop),
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is valid for
    // the call and libobs copies it; the id is leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

/// One transition (`data` in the callbacks). libobs calls in from the core
/// thread (settings, start), the audio thread (stop) and the graphics
/// thread, so it is only used shared.
struct Instance {
    /// The transition source itself. Not a reference: it owns this
    /// instance and outlives it.
    source: *mut sys::obs_source_t,
    easing: AtomicU8,
    leave: AtomicU8,
    enter: AtomicU8,
    /// Only locked for a moment, never while calling libobs: the core
    /// thread may hold a scene's lock when it starts a transition.
    past: Mutex<Past>,
    /// The graphics thread's own. Always `try_lock`ed: a source that shows
    /// the program inside the program would ask for it a second time.
    gpu: Mutex<Gpu>,
}

/// What a new start needs to know of the transition before it.
#[derive(Default)]
struct Past {
    /// The last frame of the running transition.
    last: Option<(Snapshot, Instant)>,
    /// The frame an interrupted transition stopped at.
    carried: Option<Arc<Snapshot>>,
}

/// A frame older than this wasn't interrupted by the start that finds it:
/// the transition was off the program for a while.
const INTERRUPTED: Duration = Duration::from_millis(300);

impl Instance {
    fn easing(&self) -> Easing {
        let i = usize::from(self.easing.load(Ordering::Relaxed));
        Easing::ALL.get(i).copied().unwrap_or_default()
    }

    fn style(&self) -> Style {
        let single = |a: &AtomicU8| {
            let i = usize::from(a.load(Ordering::Relaxed));
            Single::ALL.get(i).copied().unwrap_or_default()
        };
        Style {
            leave: single(&self.leave),
            enter: single(&self.enter),
        }
    }

    fn read_settings(&self, settings: *mut sys::obs_data_t) {
        let index = |key: &CStr, keys: &[&str]| {
            // SAFETY: settings is live for the callback this is called
            // from; libobs returns a NUL-terminated string it owns.
            let value = unsafe {
                let raw = sys::obs_data_get_string(settings, key.as_ptr());
                if raw.is_null() {
                    return 0;
                }
                CStr::from_ptr(raw)
            };
            let found = keys.iter().position(|k| k.as_bytes() == value.to_bytes());
            found.and_then(|i| u8::try_from(i).ok()).unwrap_or(0)
        };
        let easings = Easing::ALL.map(Easing::key);
        let singles = Single::ALL.map(Single::key);
        self.easing
            .store(index(EASING, &easings), Ordering::Relaxed);
        self.leave.store(index(LEAVE, &singles), Ordering::Relaxed);
        self.enter.store(index(ENTER, &singles), Ordering::Relaxed);
    }
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    texts().map_or(c"Move".as_ptr(), |t| t.name.as_ptr())
}

unsafe extern "C" fn get_defaults(settings: *mut sys::obs_data_t) {
    let (easing, single) = (
        cstring(Easing::default().key()),
        cstring(Single::default().key()),
    );
    // SAFETY: settings is live for the call; libobs copies the strings.
    unsafe {
        sys::obs_data_set_default_string(settings, EASING.as_ptr(), easing.as_ptr());
        sys::obs_data_set_default_string(settings, LEAVE.as_ptr(), single.as_ptr());
        sys::obs_data_set_default_string(settings, ENTER.as_ptr(), single.as_ptr());
    }
}

unsafe extern "C" fn get_properties(_data: *mut c_void) -> *mut sys::obs_properties_t {
    // SAFETY: a new properties object, which libobs takes over.
    let props = unsafe { sys::obs_properties_create() };
    let Some(texts) = texts() else {
        return props;
    };
    let list = |name: &CStr, label: &CStr, keys: &[&str], labels: &[CString]| {
        // SAFETY: props is live and ours until returned; the strings are
        // valid for the calls and libobs copies them.
        unsafe {
            let list = sys::obs_properties_add_list(
                props,
                name.as_ptr(),
                label.as_ptr(),
                sys::OBS_COMBO_TYPE_LIST,
                sys::OBS_COMBO_FORMAT_STRING,
            );
            for (key, label) in keys.iter().zip(labels) {
                let key = cstring(key);
                sys::obs_property_list_add_string(list, label.as_ptr(), key.as_ptr());
            }
        }
    };
    let singles = Single::ALL.map(Single::key);
    list(
        EASING,
        &texts.easing,
        &Easing::ALL.map(Easing::key),
        &texts.easings,
    );
    list(LEAVE, &texts.leave, &singles, &texts.singles);
    list(ENTER, &texts.enter, &singles, &texts.singles);
    props
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        source,
        easing: AtomicU8::new(0),
        leave: AtomicU8::new(0),
        enter: AtomicU8::new(0),
        past: Mutex::default(),
        gpu: Mutex::new(Gpu::default()),
    });
    instance.read_settings(settings);
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once,
    // after the last callback.
    let instance = unsafe { Box::from_raw(data.cast::<Instance>()) };
    let mut gpu = instance.gpu.into_inner().unwrap_or_else(|e| e.into_inner());
    if gpu.holds_any() {
        // SAFETY: enters the graphics context that freeing needs.
        unsafe {
            sys::obs_enter_graphics();
            gpu.free();
            sys::obs_leave_graphics();
        }
    }
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared.
    unsafe { &*data.cast::<Instance>() }.read_settings(settings);
}

unsafe extern "C" fn transition_start(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let mut past = instance.past.lock().unwrap_or_else(|e| e.into_inner());
    let last = past.last.take();
    past.carried = last
        .filter(|(_, at)| at.elapsed() < INTERRUPTED)
        .map(|(snapshot, _)| Arc::new(snapshot));
}

unsafe extern "C" fn transition_stop(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    *instance.past.lock().unwrap_or_else(|e| e.into_inner()) = Past::default();
}

// Sound crossfades evenly, whatever the easing: a source in both scenes
// keeps its level, as both shares add up to 1.
pub(crate) unsafe extern "C" fn mix_a(_data: *mut c_void, t: f32) -> f32 {
    1.0 - t
}

pub(crate) unsafe extern "C" fn mix_b(_data: *mut c_void, t: f32) -> f32 {
    t
}

unsafe extern "C" fn audio_render(
    data: *mut c_void,
    ts_out: *mut u64,
    audio: *mut sys::obs_source_audio_mix,
    mixers: u32,
    channels: usize,
    sample_rate: usize,
) -> bool {
    // SAFETY: data is our Instance; the rest is passed on as libobs gave it.
    unsafe {
        let source = (*data.cast::<Instance>()).source;
        sys::obs_transition_audio_render(
            source,
            ts_out,
            audio,
            mixers,
            channels,
            sample_rate,
            Some(mix_a),
            Some(mix_b),
        )
    }
}

unsafe extern "C" fn color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: data is our Instance; the rest is passed on as libobs gave it.
    unsafe { scenes_space((*data.cast::<Instance>()).source, count, preferred) }
}

/// The colour space a transition draws in.
///
/// # Safety
/// `source` must be a live transition and `preferred` have `count` entries
/// (null only with none).
pub(crate) unsafe fn scenes_space(
    source: *mut sys::obs_source_t,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: per the contract.
    let (own, preferred) = unsafe {
        let own = sys::obs_transition_video_get_color_space(source);
        let preferred = if preferred.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(preferred, count)
        };
        (own, preferred)
    };
    // As libobs' own transitions: the scenes' space if the caller takes
    // it, else the last one the caller names.
    match preferred.last() {
        Some(&last) if !preferred.contains(&own) => last,
        _ => own,
    }
}

unsafe extern "C" fn video_tick(data: *mut c_void, _seconds: f32) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    // Another transition took over the program: video_render, which frees
    // the textures after a transition, isn't called any more.
    let Ok(mut gpu) = instance.gpu.try_lock() else {
        return;
    };
    if gpu.holds_any() && (gpu.drawn).is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
        // SAFETY: enters the graphics context that freeing needs.
        unsafe {
            sys::obs_enter_graphics();
            gpu.free();
            sys::obs_leave_graphics();
        }
    }
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut sys::gs_effect_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let before = instance.gpu.try_lock().ok().map(|g| g.frames);
    // SAFETY: libobs calls this inside the graphics context. It keeps the
    // transition's state, draws the scene when nothing moves, and calls
    // `draw_frame` with our data while something does. As in Fade, scenes
    // are drawn in linear light; the setting is put back.
    unsafe {
        let previous = sys::gs_set_linear_srgb(true);
        sys::obs_transition_video_render(instance.source, Some(draw_frame));
        sys::gs_set_linear_srgb(previous);
    }
    // Over (or not begun): give the textures back.
    if let (Some(before), Ok(mut gpu)) = (before, instance.gpu.try_lock())
        && gpu.frames == before
        && gpu.holds_any()
    {
        // SAFETY: inside the graphics context, see above.
        unsafe { gpu.free() };
    }
}

/// Draws one frame of a running transition over what is in the render
/// target. `a` and `b` are the two scenes as pictures of the canvas size.
///
/// Panics would abort the program here (an `extern "C"` function), so
/// nothing below indexes with a number it didn't make itself.
unsafe extern "C" fn draw_frame(
    data: *mut c_void,
    a: *mut sys::gs_texture_t,
    b: *mut sys::gs_texture_t,
    t: f32,
    cx: u32,
    cy: u32,
) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let mut gpu = match instance.gpu.try_lock() {
        Ok(gpu) => gpu,
        // A panic elsewhere left it; the textures are still ours.
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    gpu.frames = gpu.frames.wrapping_add(1);
    gpu.drawn = Some(Instant::now());
    let p = instance.easing().at(t);
    let canvas = (cx, cy);

    // SAFETY: called by obs_transition_video_render inside the graphics
    // context, on the thread that holds it; the transition is live. The
    // scenes are references of our own, released when they drop.
    unsafe {
        let old = SourceRef::take(sys::obs_transition_get_source(
            instance.source,
            sys::OBS_TRANSITION_SOURCE_A,
        ));
        let new = SourceRef::take(sys::obs_transition_get_source(
            instance.source,
            sys::OBS_TRANSITION_SOURCE_B,
        ));
        let mut refs = Refs::default();
        let items = |scene: &Option<SourceRef>, refs: &mut Refs| match scene {
            Some(scene) => read_scene(scene.0, canvas, refs),
            None => Some(Vec::new()),
        };
        let (Some(from), Some(to)) = (items(&old, &mut refs), items(&new, &mut refs)) else {
            // Not two plain scenes: they fade as pictures.
            let q = p.clamp(0.0, 1.0);
            gpu.crossfade_pictures(a, b, q, canvas);
            return;
        };
        let identity = |s: &Option<SourceRef>| s.as_ref().map_or(0, |s| s.0.addr());
        let scenes = [identity(&old), identity(&new)];
        let carried = {
            let past = instance.past.lock().unwrap_or_else(|e| e.into_inner());
            past.carried.clone()
        };
        let size = (cx as f32, cy as f32);
        let style = instance.style();
        let plan = Plan::new(from, to, scenes, size, style, carried.as_deref());
        gpu.draw(&plan, p, &refs, canvas);

        let snapshot = plan.snapshot(scenes, p);
        let mut past = instance.past.lock().unwrap_or_else(|e| e.into_inner());
        past.last = Some((snapshot, Instant::now()));
    }
}

/// A source reference, released on drop.
pub(crate) struct SourceRef(pub(crate) *mut sys::obs_source_t);

impl SourceRef {
    /// Takes over a reference; `None` for null.
    pub(crate) fn take(raw: *mut sys::obs_source_t) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }
}

impl Drop for SourceRef {
    fn drop(&mut self) {
        // SAFETY: we own one reference; libobs runs while a transition lives.
        unsafe { sys::obs_source_release(self.0) };
    }
}

/// The items read for one frame; [`Item::slot`] is an index here. Holds a
/// reference to each item and to what it shows, so a source removed on
/// another thread meanwhile stays alive until the frame is done.
#[derive(Default)]
struct Refs(Vec<ItemRef>);

struct ItemRef {
    item: *mut sys::obs_sceneitem_t,
    /// The item's source, or its show or hide transition while one runs.
    shown: SourceRef,
}

impl Drop for ItemRef {
    fn drop(&mut self) {
        // SAFETY: we own one reference. If it is the last one, libobs frees
        // the item's texture, which this thread's graphics context allows.
        unsafe { sys::obs_sceneitem_release(self.item) };
    }
}

/// The visible items of `scene` on a canvas of this size, bottom first;
/// `None` if it can't be drawn item by item.
///
/// # Safety
/// `scene` must be live. Call inside the graphics context, without any
/// scene locked.
unsafe fn read_scene(
    scene: *mut sys::obs_source_t,
    canvas: (u32, u32),
    refs: &mut Refs,
) -> Option<Vec<Item>> {
    // SAFETY: per the contract; the scene pointer belongs to its source.
    unsafe {
        let raw = sys::obs_scene_from_source(scene);
        if raw.is_null() || has_filters(scene) {
            return None;
        }
        let mut reader = Reader {
            refs,
            items: Vec::new(),
            groups: Vec::new(),
            linear: sys::gs_get_linear_srgb(),
        };
        sys::obs_scene_enum_items(raw, Some(read_item), (&raw mut reader).cast());
        let Reader {
            mut items, groups, ..
        } = reader;
        // Groups after the scene, so only one scene is locked at a time.
        for (index, group) in groups {
            let mut reader = Reader {
                refs: &mut *refs,
                items: Vec::new(),
                groups: Vec::new(),
                // Only groups drawn directly are taken apart.
                linear: true,
            };
            sys::obs_sceneitem_group_enum_items(group, Some(read_item), (&raw mut reader).cast());
            if let Some(item) = items.get_mut(index) {
                item.parts = reader.items;
            }
        }
        // A scene of another size is fitted into the canvas, as libobs
        // does it (aspect ratio kept, top left).
        let (w, h) = (
            sys::obs_source_get_width(scene) as f32,
            sys::obs_source_get_height(scene) as f32,
        );
        let fit = (canvas.0 as f32 / w).min(canvas.1 as f32 / h);
        if fit.is_finite() && fit != 1.0 {
            for item in &mut items {
                item.pose = item.pose.scaled(fit);
            }
        }
        Some(items)
    }
}

/// What [`read_item`] fills.
struct Reader<'a> {
    refs: &'a mut Refs,
    items: Vec<Item>,
    /// Groups that can be taken apart: their index in `items`, and the
    /// item (kept alive by `refs`).
    groups: Vec<(usize, *mut sys::obs_sceneitem_t)>,
    /// Whether the scene is drawn in linear light.
    linear: bool,
}

/// Adds a visible item to the [`Reader`] behind `param`.
unsafe extern "C" fn read_item(
    _scene: *mut sys::obs_scene_t,
    item: *mut sys::obs_sceneitem_t,
    param: *mut c_void,
) -> bool {
    // SAFETY: param is the Reader of the enumeration this is called from,
    // which nothing else uses meanwhile. The item is live and its scene
    // locked, so its source and its transitions are too; what is kept
    // longer gets a reference.
    unsafe {
        let reader = &mut *param.cast::<Reader<'_>>();
        let visible = sys::obs_sceneitem_visible(item);
        let transition = sys::obs_sceneitem_get_transition(item, visible);
        let running = !transition.is_null() && sys::obs_transition_is_active(transition);
        let source = sys::obs_sceneitem_get_source(item);
        if source.is_null() || !(visible || running) {
            return true;
        }
        let Some((size, pose)) = read_pose(item, source) else {
            // Nothing to see (a capture without its window, an audio source).
            return true;
        };
        let shown = if running { transition } else { source };
        let Some(shown) = SourceRef::take(sys::obs_source_get_ref(shown)) else {
            return true;
        };
        let look = Look {
            blend: sys::obs_sceneitem_get_blending_mode(item),
            srgb_off: sys::obs_sceneitem_get_blending_method(item)
                == sys::OBS_BLEND_METHOD_SRGB_OFF,
        };
        let filter = sys::obs_sceneitem_get_scale_filter(item);
        // libobs draws an item directly if it can, else as a picture made
        // the way the scene itself is drawn. Only a source that knows about
        // linear light follows either.
        let direct = look == Look::default()
            && filter == sys::OBS_SCALE_DISABLE
            && pose.crop == [0.0; 4]
            && (sys::obs_sceneitem_is_group(item)
                || sys::obs_source_get_type(source) != sys::OBS_SOURCE_TYPE_SCENE);
        let aware = knows_linear(shown.0);
        let how = How {
            filter,
            direct,
            source_linear: aware && (direct || reader.linear),
            linear: if direct { aware } else { !look.srgb_off },
        };
        if sys::obs_sceneitem_is_group(item) && !running && direct && !has_filters(source) {
            reader.groups.push((reader.items.len(), item));
        }
        reader.items.push(Item {
            slot: reader.refs.0.len(),
            leaving: !visible,
            id: item.addr(),
            source: source.addr(),
            size,
            pose,
            look,
            how,
            parts: Vec::new(),
        });
        sys::obs_sceneitem_addref(item);
        reader.refs.0.push(ItemRef { item, shown });
        true
    }
}

/// A libobs `matrix4`: rows for x, y, z and the translation, 16-byte
/// aligned for its SSE code. The bindings leave the type opaque.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub(crate) struct Matrix([[f32; 4]; 4]);

const _: () = assert!(std::mem::size_of::<Matrix>() == 4 * std::mem::size_of::<sys::vec4>());

/// The size of an item's source and how the item shows it, in the pixels of
/// its scene. `None` if there is nothing to see.
///
/// # Safety
/// `item` must be live and `source` its source.
unsafe fn read_pose(
    item: *mut sys::obs_sceneitem_t,
    source: *mut sys::obs_source_t,
) -> Option<((u32, u32), Pose)> {
    let mut crop = sys::obs_sceneitem_crop::default();
    let mut matrix = Matrix::default();
    // SAFETY: per the contract; crop and matrix are valid out-pointers, and
    // Matrix has the size and alignment of libobs' matrix4.
    let (size, degrees) = unsafe {
        sys::obs_sceneitem_get_crop(item, &mut crop);
        sys::obs_sceneitem_get_draw_transform(item, (&raw mut matrix).cast());
        (
            (
                sys::obs_source_get_width(source),
                sys::obs_source_get_height(source),
            ),
            sys::obs_sceneitem_get_rot(item),
        )
    };
    let rotation = degrees.to_radians();
    let (sin, cos) = rotation.sin_cos();
    let [[a, b, ..], [c, d, ..], _, [x, y, ..]] = matrix.0;
    // Undoing the rotation leaves the scale, with its sign.
    let scale = [a * cos + b * sin, d * cos - c * sin];
    let mut crop = [crop.left, crop.top, crop.right, crop.bottom].map(|v| v.max(0) as f32);
    let visible = |crop: &[f32; 4]| {
        [
            size.0 as f32 - crop[0] - crop[2],
            size.1 as f32 - crop[1] - crop[3],
        ]
    };
    // SAFETY: the item is live.
    if unsafe { sys::obs_sceneitem_get_bounds_crop(item) } {
        // SAFETY: the item is live; bounds is a valid out-pointer, and vec2
        // is plain floats, so reading it as an array is always valid.
        let (kind, align, bounds) = unsafe {
            let mut bounds = sys::vec2::default();
            sys::obs_sceneitem_get_bounds(item, &mut bounds);
            (
                sys::obs_sceneitem_get_bounds_type(item),
                sys::obs_sceneitem_get_bounds_alignment(item),
                bounds.__bindgen_anon_1.ptr,
            )
        };
        let side = |low: u32, high: u32| match align {
            a if a & low != 0 => -1,
            a if a & high != 0 => 1,
            _ => 0,
        };
        use crate::align;
        if matches!(
            kind,
            sys::OBS_BOUNDS_SCALE_OUTER
                | sys::OBS_BOUNDS_SCALE_TO_WIDTH
                | sys::OBS_BOUNDS_SCALE_TO_HEIGHT
        ) {
            let sides = [
                side(align::LEFT, align::RIGHT),
                side(align::TOP, align::BOTTOM),
            ];
            let more = bounds_crop(visible(&crop), scale, bounds, sides);
            crop = std::array::from_fn(|i| crop[i] + more[i]);
        }
    }
    let [w, h] = visible(&crop);
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let pose = Pose {
        center: [w / 2.0 * a + h / 2.0 * c + x, w / 2.0 * b + h / 2.0 * d + y],
        size: [w * scale[0], h * scale[1]],
        rotation,
        crop,
        opacity: 1.0,
    };
    Some((size, pose))
}

/// Whether `source` has a filter that is switched on.
///
/// # Safety
/// `source` must be live.
unsafe fn has_filters(source: *mut sys::obs_source_t) -> bool {
    unsafe extern "C" fn check(
        _parent: *mut sys::obs_source_t,
        filter: *mut sys::obs_source_t,
        param: *mut c_void,
    ) {
        // SAFETY: param is the bool below; the filter is live while libobs
        // lists it.
        unsafe { *param.cast::<bool>() |= sys::obs_source_enabled(filter) };
    }
    let mut found = false;
    // SAFETY: per the contract; `found` outlives the call.
    unsafe {
        if sys::obs_source_filter_count(source) > 0 {
            sys::obs_source_enum_filters(source, Some(check), (&raw mut found).cast());
        }
    }
    found
}

/// Whether `source` draws itself in linear light when asked to. libobs
/// decides by the last filter if there is one.
///
/// # Safety
/// `source` must be live.
unsafe fn knows_linear(source: *mut sys::obs_source_t) -> bool {
    unsafe extern "C" fn check(
        _parent: *mut sys::obs_source_t,
        filter: *mut sys::obs_source_t,
        param: *mut c_void,
    ) {
        // SAFETY: param is the variable below; the filter is live while
        // libobs lists it, the last one in the chain at the end.
        // Audio filters draw nothing.
        unsafe {
            let last = &mut *param.cast::<Option<u32>>();
            let flags = sys::obs_source_get_output_flags(filter);
            if flags & sys::OBS_SOURCE_VIDEO != 0 && sys::obs_source_enabled(filter) {
                *last = Some(flags);
            }
        }
    }
    let mut last = None::<u32>;
    // SAFETY: per the contract; `last` outlives the call.
    let flags = unsafe {
        if sys::obs_source_filter_count(source) > 0 {
            sys::obs_source_enum_filters(source, Some(check), (&raw mut last).cast());
        }
        last.unwrap_or_else(|| sys::obs_source_get_output_flags(source))
    };
    // Frames of asynchronous sources are drawn by libobs itself.
    flags & (sys::OBS_SOURCE_SRGB | sys::OBS_SOURCE_ASYNC) != 0
}

// --- Drawing ----------------------------------------------------------------

/// The transition's textures. Made, used and freed inside the graphics
/// context only; kept from frame to frame while a transition runs, so a
/// frame normally makes none.
#[derive(Default)]
struct Gpu {
    /// One per motion of the plan.
    textures: Vec<Target>,
    /// What goes and what comes, the size of the canvas.
    layers: [Target; 2],
    /// For the scale filter "point".
    point: Option<Sampler>,
    /// Frames drawn, to notice when a transition is over.
    frames: u32,
    drawn: Option<Instant>,
}

/// A texture to draw into (`gs_texrender_t`), made on first use.
pub(crate) struct Target {
    pub(crate) raw: *mut sys::gs_texrender_t,
}

impl Default for Target {
    fn default() -> Self {
        Self {
            raw: std::ptr::null_mut(),
        }
    }
}

struct Sampler(*mut sys::gs_samplerstate_t);

// SAFETY: the pointers are only used inside the graphics context, which one
// thread holds at a time, and the Mutex around Gpu keeps users apart.
unsafe impl Send for Target {}
// SAFETY: as for Target.
unsafe impl Send for Sampler {}

/// The colour space of the current render target, and the texture format
/// that goes with it (libobs' `gs_get_format_from_space`).
///
/// # Safety
/// Only inside the graphics context.
unsafe fn target_space() -> (sys::gs_color_space, sys::gs_color_format) {
    // SAFETY: per the contract.
    let space = unsafe { sys::gs_get_color_space() };
    let format = if space == sys::GS_CS_SRGB {
        sys::GS_RGBA
    } else {
        sys::GS_RGBA16F
    };
    (space, format)
}

impl Target {
    /// Runs `draw` with this texture, cleared and `width`×`height`, as the
    /// render target, one unit per pixel. `None` if there is no texture.
    ///
    /// # Safety
    /// Only inside the graphics context. `draw` must leave the matrix and
    /// blend stacks as it found them.
    pub(crate) unsafe fn render(
        &mut self,
        size: (u32, u32),
        draw: impl FnOnce(),
    ) -> Option<*mut sys::gs_texture_t> {
        // SAFETY: per the contract.
        unsafe { self.render_as(target_space(), size, draw) }
    }

    /// [`Target::render`] in a colour space and texture format of its own.
    ///
    /// # Safety
    /// As for [`Target::render`].
    pub(crate) unsafe fn render_as(
        &mut self,
        (space, format): (sys::gs_color_space, sys::gs_color_format),
        (width, height): (u32, u32),
        draw: impl FnOnce(),
    ) -> Option<*mut sys::gs_texture_t> {
        // SAFETY: per the contract. begin pushes the target, viewport,
        // projection and matrix, end puts them back; between them the
        // target is ours.
        unsafe {
            if !self.raw.is_null() && sys::gs_texrender_get_format(self.raw) != format {
                self.free();
            }
            if self.raw.is_null() {
                self.raw = sys::gs_texrender_create(format, sys::GS_ZS_NONE);
            }
            if self.raw.is_null() {
                return None;
            }
            sys::gs_texrender_reset(self.raw);
            if !sys::gs_texrender_begin_with_color_space(self.raw, width, height, space) {
                return None;
            }
            let clear = vec4([0.0; 4]);
            sys::gs_clear(sys::GS_CLEAR_COLOR, &clear, 0.0, 0);
            sys::gs_ortho(0.0, width as f32, 0.0, height as f32, -100.0, 100.0);
            sys::gs_blend_state_push();
            sys::gs_reset_blend_state();
            draw();
            sys::gs_blend_state_pop();
            sys::gs_texrender_end(self.raw);
            let texture = sys::gs_texrender_get_texture(self.raw);
            (!texture.is_null()).then_some(texture)
        }
    }

    /// The texture last rendered.
    ///
    /// # Safety
    /// Only inside the graphics context.
    pub(crate) unsafe fn texture(&self) -> *mut sys::gs_texture_t {
        // SAFETY: per the contract; libobs returns null for null.
        unsafe { sys::gs_texrender_get_texture(self.raw) }
    }

    /// # Safety
    /// Only inside the graphics context.
    pub(crate) unsafe fn free(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: per the contract; the texture is ours and forgotten.
            unsafe { sys::gs_texrender_destroy(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

impl Gpu {
    fn holds_any(&self) -> bool {
        !self.textures.is_empty()
            || self.point.is_some()
            || self.layers.iter().any(|l| !l.raw.is_null())
    }

    /// # Safety
    /// Only inside the graphics context.
    unsafe fn free(&mut self) {
        // SAFETY: per the contract; everything is ours.
        unsafe {
            for target in self.textures.iter_mut().chain(&mut self.layers) {
                target.free();
            }
            if let Some(Sampler(raw)) = self.point.take() {
                sys::gs_samplerstate_destroy(raw);
            }
        }
        self.textures.clear();
    }

    /// The sampler for the scale filter "point"; null if there is none.
    ///
    /// # Safety
    /// Only inside the graphics context.
    unsafe fn point_sampler(&mut self) -> *mut sys::gs_samplerstate_t {
        if self.point.is_none() {
            let info = sys::gs_sampler_info {
                filter: sys::GS_FILTER_POINT,
                address_u: sys::GS_ADDRESS_CLAMP,
                address_v: sys::GS_ADDRESS_CLAMP,
                address_w: sys::GS_ADDRESS_CLAMP,
                max_anisotropy: 1,
                border_color: 0,
            };
            // SAFETY: per the contract; info is valid for the call.
            let raw = unsafe { sys::gs_samplerstate_create(&info) };
            self.point = (!raw.is_null()).then_some(Sampler(raw));
        }
        self.point.as_ref().map_or(std::ptr::null_mut(), |s| s.0)
    }

    /// Draws `plan` at `p` into the current render target.
    ///
    /// # Safety
    /// Only inside the graphics context, with the canvas mapped to the
    /// render target by the current matrix and projection. `refs` must be
    /// what the plan's slots point into.
    unsafe fn draw(&mut self, plan: &Plan, p: f32, refs: &Refs, canvas: (u32, u32)) {
        let order = plan.order(p);
        if self.textures.len() < plan.motions.len() {
            (self.textures).resize_with(plan.motions.len(), Target::default);
        }
        // SAFETY: per the contract, for every call below. The blend state
        // is pushed and popped around our changes.
        unsafe {
            let point = if plan
                .motions
                .iter()
                .any(|m| m.how(p).filter == sys::OBS_SCALE_POINT)
            {
                self.point_sampler()
            } else {
                std::ptr::null_mut()
            };
            // An item that is shown whole and as it is needs no texture.
            // `own` is whether it has its own opacity, not a layer's.
            let in_place = |m: usize, own: bool| {
                let motion = &plan.motions[m];
                motion.how(p).direct && motion.is_whole() && !(own && motion.pose(p).opacity < 1.0)
            };
            // Every other one into its texture first, with its opacity
            // unless a layer takes care of that.
            for step in &order.steps {
                let (members, own) = match step {
                    Step::Item(m) => (std::slice::from_ref(m), true),
                    Step::Crossfade { old, new, .. } => (&order.members[old.start..new.end], false),
                };
                for &m in members.iter().filter(|&&m| !in_place(m, own)) {
                    let motion = &plan.motions[m];
                    let opacity = if own { motion.pose(p).opacity } else { 1.0 };
                    let how = motion.how(p);
                    if let Some(item) = refs.0.get(motion.slot(p)) {
                        render_item(&mut self.textures[m], motion, how, item.shown.0, opacity);
                    }
                }
            }
            let textures = &self.textures;
            let place = |m: usize, own: bool| {
                let motion = &plan.motions[m];
                if !in_place(m, own) {
                    draw_item(&textures[m], motion, p, point);
                } else if let Some(item) = refs.0.get(motion.slot(p)) {
                    draw_source(item.shown.0, motion, p);
                }
            };
            sys::gs_blend_state_push();
            for step in &order.steps {
                match step {
                    Step::Item(m) => place(*m, true),
                    Step::Crossfade { old, new, shares } => {
                        let [first, second] = &mut self.layers;
                        let draw = |range: &std::ops::Range<usize>| {
                            order.members[range.clone()]
                                .iter()
                                .for_each(|&m| place(m, false));
                        };
                        crossfade(
                            first,
                            second,
                            *shares,
                            canvas,
                            [!old.is_empty(), !new.is_empty()],
                            || draw(old),
                            || draw(new),
                        );
                    }
                }
            }
            sys::gs_blend_state_pop();
        }
    }

    /// Fades from the picture `a` to `b`, both of the canvas size.
    ///
    /// # Safety
    /// As [`Gpu::draw`]; the textures must be live or null.
    unsafe fn crossfade_pictures(
        &mut self,
        a: *mut sys::gs_texture_t,
        b: *mut sys::gs_texture_t,
        p: f32,
        canvas: (u32, u32),
    ) {
        let [first, second] = &mut self.layers;
        // SAFETY: per the contract.
        unsafe {
            let picture = |texture| {
                set_blending(sys::OBS_BLEND_NORMAL);
                draw_picture(texture);
            };
            sys::gs_blend_state_push();
            crossfade(
                first,
                second,
                [1.0 - p, p],
                canvas,
                [!a.is_null(), !b.is_null()],
                || picture(a),
                || picture(b),
            );
            sys::gs_blend_state_pop();
        }
    }
}

/// Draws two layers with their shares: `old * shares[0] + new * shares[1]`,
/// over what is there. Unlike two layers faded one over the other this
/// doesn't let the background through halfway.
///
/// # Safety
/// As [`Gpu::draw`]. `draw_old` and `draw_new` must leave the matrix and
/// blend stacks as they found them.
pub(crate) unsafe fn crossfade(
    first: &mut Target,
    second: &mut Target,
    shares: [f32; 2],
    canvas: (u32, u32),
    has: [bool; 2],
    draw_old: impl FnOnce(),
    draw_new: impl FnOnce(),
) {
    // SAFETY: per the contract.
    unsafe {
        let new = has[1]
            .then(|| {
                second.render(canvas, || {
                    draw_new();
                    dim(canvas, shares[1], sys::OBS_BLEND_NORMAL, true);
                })
            })
            .flatten();
        let sum = first.render(canvas, || {
            if has[0] {
                draw_old();
                dim(canvas, shares[0], sys::OBS_BLEND_NORMAL, true);
            }
            if let Some(new) = new {
                set_blending(sys::OBS_BLEND_ADDITIVE);
                draw_picture(new);
            }
        });
        if let Some(sum) = sum {
            set_blending(sys::OBS_BLEND_NORMAL);
            draw_picture(sum);
        }
    }
}

/// Renders what `motion` shows of `shown` into `target`, faded to `opacity`.
///
/// # Safety
/// Only inside the graphics context; `shown` must be live.
unsafe fn render_item(
    target: &mut Target,
    motion: &Motion,
    how: How,
    shown: *mut sys::obs_source_t,
    opacity: f32,
) {
    let [left, top, right, bottom] = motion.texture_crop();
    let size = (
        motion.size.0.saturating_sub(left + right),
        motion.size.1.saturating_sub(top + bottom),
    );
    if size.0 == 0 || size.1 == 0 {
        return;
    }
    // SAFETY: per the contract. The source draws itself at 0,0 in the
    // current matrix, converted to the target's colour space by libobs.
    unsafe {
        target.render(size, || {
            sys::gs_matrix_push();
            sys::gs_matrix_translate3f(-(left as f32), -(top as f32), 0.0);
            let previous = sys::gs_set_linear_srgb(how.source_linear);
            sys::obs_source_video_render(shown);
            sys::gs_set_linear_srgb(previous);
            sys::gs_matrix_pop();
            if opacity < 1.0 {
                dim(size, opacity, motion.look.blend, how.linear);
            }
        });
    }
}

/// Fades the render target, which holds premultiplied colours, to
/// `opacity`, so that drawing it with the blending mode `blend` has that
/// much of its effect; in linear light if it is drawn that way.
///
/// # Safety
/// Only inside the graphics context, inside [`Target::render`].
pub(crate) unsafe fn dim(
    size: (u32, u32),
    opacity: f32,
    blend: sys::obs_blending_type,
    linear: bool,
) {
    // SAFETY: per the contract; the solid effect is a libobs built-in, and
    // the blend state and the framebuffer setting are put back.
    unsafe {
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_SOLID);
        if effect.is_null() {
            return;
        }
        // Everything there times the drawn alpha. "Darken" takes the
        // smaller value, so without effect it has to be white, not black.
        let (color, source) = if blend == sys::OBS_BLEND_DARKEN {
            (1.0, sys::GS_BLEND_INVSRCALPHA)
        } else {
            (0.0, sys::GS_BLEND_ZERO)
        };
        let param = sys::gs_effect_get_param_by_name(effect, c"color".as_ptr());
        sys::gs_effect_set_vec4(param, &vec4([color, color, color, opacity]));
        let previous = sys::gs_framebuffer_srgb_enabled();
        sys::gs_enable_framebuffer_srgb(linear);
        sys::gs_blend_state_push();
        sys::gs_enable_blending(true);
        sys::gs_blend_function_separate(
            source,
            sys::GS_BLEND_SRCALPHA,
            sys::GS_BLEND_ZERO,
            sys::GS_BLEND_SRCALPHA,
        );
        sys::gs_blend_op(sys::GS_BLEND_OP_ADD);
        while sys::gs_effect_loop(effect, c"Solid".as_ptr()) {
            sys::gs_draw_sprite(std::ptr::null_mut(), 0, size.0, size.1);
        }
        sys::gs_blend_state_pop();
        sys::gs_enable_framebuffer_srgb(previous);
    }
}

/// Lets `shown` draw itself where `motion` is at `p`.
///
/// # Safety
/// Only inside the graphics context, with the canvas mapped to the render
/// target; `shown` must be live. Changes the blend state.
unsafe fn draw_source(shown: *mut sys::obs_source_t, motion: &Motion, p: f32) {
    let pose = motion.pose(p);
    let size = [motion.size.0 as f32, motion.size.1 as f32];
    let [w, h] = pose.size;
    if w.abs() < 0.01 || h.abs() < 0.01 {
        return;
    }
    let matrix = placed(&pose);
    // SAFETY: per the contract. The matrix has libobs' layout and is
    // copied; the matrix stack and the linear-light setting are put back.
    unsafe {
        let previous = sys::gs_set_linear_srgb(motion.how(p).source_linear);
        sys::gs_matrix_push();
        sys::gs_matrix_mul((&raw const matrix).cast());
        sys::gs_matrix_scale3f(w / size[0], h / size[1], 1.0);
        sys::gs_matrix_translate3f(-size[0] / 2.0, -size[1] / 2.0, 0.0);
        sys::gs_reset_blend_state();
        sys::obs_source_video_render(shown);
        sys::gs_matrix_pop();
        sys::gs_set_linear_srgb(previous);
    }
}

/// The matrix that turns something around 0,0 and moves it to where `pose`
/// has its middle.
fn placed(pose: &Pose) -> Matrix {
    turned(pose.center, pose.rotation)
}

/// The matrix that turns something around 0,0 and moves that to `center`.
pub(crate) fn turned(center: [f32; 2], rotation: f32) -> Matrix {
    let (sin, cos) = rotation.sin_cos();
    Matrix([
        [cos, sin, 0.0, 0.0],
        [-sin, cos, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [center[0], center[1], 0.0, 1.0],
    ])
}

/// Draws a motion's texture where it is at `p`.
///
/// # Safety
/// Only inside the graphics context, with the canvas mapped to the render
/// target; `point` must be a live sampler or null. Changes the blend state.
unsafe fn draw_item(target: &Target, motion: &Motion, p: f32, point: *mut sys::gs_samplerstate_t) {
    let pose = motion.pose(p);
    let how = motion.how(p);
    let base = motion.texture_crop().map(|v| v as f32);
    let size = [motion.size.0 as f32, motion.size.1 as f32];
    // The shown region of the source, and the texture's share of it.
    let region = [
        size[0] - pose.crop[0] - pose.crop[2],
        size[1] - pose.crop[1] - pose.crop[3],
    ];
    let texture_size = [size[0] - base[0] - base[2], size[1] - base[1] - base[3]];
    let [w, h] = pose.size;
    if region.iter().chain(&texture_size).any(|v| *v < 0.5) || w.abs() < 0.01 || h.abs() < 0.01 {
        return;
    }
    let start = [
        (pose.crop[0] - base[0]) / texture_size[0],
        (pose.crop[1] - base[1]) / texture_size[1],
    ];
    let end = [
        start[0] + region[0] / texture_size[0],
        start[1] + region[1] / texture_size[1],
    ];
    let scale = [(w / region[0]).abs(), (h / region[1]).abs()];
    let matrix = placed(&pose);

    // SAFETY: per the contract. The matrix has libobs' layout and is
    // copied; the effects are libobs built-ins; the matrix stack and the
    // linear-light setting are put back.
    unsafe {
        let texture = target.texture();
        if texture.is_null() || (sys::gs_texture_get_width(texture) as f32) != texture_size[0] {
            // Not rendered this frame.
            return;
        }
        let (effect, technique) = scaler(how.filter, scale);
        if effect.is_null() {
            return;
        }
        let image = sys::gs_effect_get_param_by_name(effect, c"image".as_ptr());
        if how.filter == sys::OBS_SCALE_POINT && !point.is_null() {
            sys::gs_effect_set_next_sampler(image, point);
        }
        set_base_size(effect, texture_size);

        let previous = sys::gs_set_linear_srgb(how.linear);
        sys::gs_matrix_push();
        sys::gs_matrix_mul((&raw const matrix).cast());
        set_blending(motion.look.blend);
        let corners = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let uv = [start, end];
        draw_textured(effect, technique, texture, || {
            for (x, y) in corners {
                sys::gs_texcoord(uv[x][0], uv[y][1], 0);
                sys::gs_vertex2f((x as f32 - 0.5) * w, (y as f32 - 0.5) * h);
            }
        });
        sys::gs_matrix_pop();
        sys::gs_set_linear_srgb(previous);
    }
}

/// Tells a scale filter's effect the size of the texture it reads.
///
/// # Safety
/// Only inside the graphics context; `effect` must be live.
pub(crate) unsafe fn set_base_size(effect: *mut sys::gs_effect_t, size: [f32; 2]) {
    let set = |name: &CStr, value: [f32; 2]| {
        // SAFETY: per the contract; the value is copied.
        unsafe {
            let param = sys::gs_effect_get_param_by_name(effect, name.as_ptr());
            if !param.is_null() {
                let value = sys::vec2 {
                    __bindgen_anon_1: sys::vec2__bindgen_ty_1 { ptr: value },
                };
                sys::gs_effect_set_vec2(param, &value);
            }
        }
    };
    set(c"base_dimension", size);
    set(c"base_dimension_i", size.map(|v| 1.0 / v));
}

/// The effect and technique for a scale filter at this scale, as libobs
/// chooses them for scene items.
///
/// # Safety
/// Only while libobs' video runs.
pub(crate) unsafe fn scaler(
    filter: sys::obs_scale_type,
    [sx, sy]: [f32; 2],
) -> (*mut sys::gs_effect_t, &'static CStr) {
    let whole = (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4;
    let (effect, technique) = match filter {
        sys::OBS_SCALE_DISABLE | sys::OBS_SCALE_POINT => (sys::OBS_EFFECT_DEFAULT, c"Draw"),
        _ if whole => (sys::OBS_EFFECT_DEFAULT, c"Draw"),
        _ if sx < 0.5 || sy < 0.5 => (sys::OBS_EFFECT_BILINEAR_LOWRES, c"Draw"),
        sys::OBS_SCALE_BICUBIC => (sys::OBS_EFFECT_BICUBIC, c"Draw"),
        sys::OBS_SCALE_LANCZOS => (sys::OBS_EFFECT_LANCZOS, c"Draw"),
        sys::OBS_SCALE_AREA if sx >= 1.0 && sy >= 1.0 => (sys::OBS_EFFECT_AREA, c"DrawUpscale"),
        sys::OBS_SCALE_AREA => (sys::OBS_EFFECT_AREA, c"Draw"),
        _ => (sys::OBS_EFFECT_DEFAULT, c"Draw"),
    };
    // SAFETY: per the contract; returns a built-in effect or null.
    (unsafe { sys::obs_get_base_effect(effect) }, technique)
}

/// Sets the blend state for premultiplied colours in a blending mode, with
/// the factors libobs uses for scene items.
///
/// # Safety
/// Only inside the graphics context, with the blend state pushed.
pub(crate) unsafe fn set_blending(mode: sys::obs_blending_type) {
    use sys::{
        GS_BLEND_DSTALPHA as DST_A, GS_BLEND_DSTCOLOR as DST_C, GS_BLEND_INVSRCALPHA as INV_A,
        GS_BLEND_INVSRCCOLOR as INV_C, GS_BLEND_ONE as ONE,
    };
    // Source and destination factor for colour, then for alpha.
    let (factors, op) = match mode {
        sys::OBS_BLEND_ADDITIVE => ([ONE, ONE, ONE, ONE], sys::GS_BLEND_OP_ADD),
        sys::OBS_BLEND_SUBTRACT => ([ONE, ONE, ONE, ONE], sys::GS_BLEND_OP_REVERSE_SUBTRACT),
        sys::OBS_BLEND_SCREEN => ([ONE, INV_C, ONE, INV_A], sys::GS_BLEND_OP_ADD),
        sys::OBS_BLEND_MULTIPLY => ([DST_C, INV_A, DST_A, INV_A], sys::GS_BLEND_OP_ADD),
        sys::OBS_BLEND_LIGHTEN => ([ONE, ONE, ONE, ONE], sys::GS_BLEND_OP_MAX),
        sys::OBS_BLEND_DARKEN => ([ONE, ONE, ONE, ONE], sys::GS_BLEND_OP_MIN),
        _ => ([ONE, INV_A, ONE, INV_A], sys::GS_BLEND_OP_ADD),
    };
    // SAFETY: per the contract.
    unsafe {
        sys::gs_enable_blending(true);
        sys::gs_blend_function_separate(factors[0], factors[1], factors[2], factors[3]);
        sys::gs_blend_op(op);
    }
}

/// Draws a picture of the canvas size over the canvas, in linear light and
/// with the blend state as it is.
///
/// # Safety
/// Only inside the graphics context; `texture` must be live.
pub(crate) unsafe fn draw_picture(texture: *mut sys::gs_texture_t) {
    // SAFETY: per the contract; the default effect is a libobs built-in.
    unsafe {
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_DEFAULT);
        if effect.is_null() {
            return;
        }
        let previous = sys::gs_set_linear_srgb(true);
        let (w, h) = (
            sys::gs_texture_get_width(texture) as f32,
            sys::gs_texture_get_height(texture) as f32,
        );
        draw_textured(effect, c"Draw", texture, || {
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                sys::gs_texcoord(x, y, 0);
                sys::gs_vertex2f(x * w, y * h);
            }
        });
        sys::gs_set_linear_srgb(previous);
    }
}

/// Draws the four corners `vertices` gives (a triangle strip) with
/// `texture`, in linear light if that is on.
///
/// # Safety
/// Only inside the graphics context; `effect` and `texture` must be live.
pub(crate) unsafe fn draw_textured(
    effect: *mut sys::gs_effect_t,
    technique: &CStr,
    texture: *mut sys::gs_texture_t,
    vertices: impl Fn(),
) {
    // SAFETY: per the contract. The vertices go to libobs' own immediate
    // buffer, so nothing is allocated; the framebuffer setting is put back.
    unsafe {
        let linear = sys::gs_get_linear_srgb();
        let previous = sys::gs_framebuffer_srgb_enabled();
        sys::gs_enable_framebuffer_srgb(linear);
        let image = sys::gs_effect_get_param_by_name(effect, c"image".as_ptr());
        if linear {
            sys::gs_effect_set_texture_srgb(image, texture);
        } else {
            sys::gs_effect_set_texture(image, texture);
        }
        while sys::gs_effect_loop(effect, technique.as_ptr()) {
            sys::gs_render_start(false);
            vertices();
            sys::gs_render_stop(sys::GS_TRISTRIP);
        }
        sys::gs_enable_framebuffer_srgb(previous);
    }
}

fn vec4(v: [f32; 4]) -> sys::vec4 {
    sys::vec4 {
        __bindgen_anon_1: sys::vec4__bindgen_ty_1 { ptr: v },
    }
}
