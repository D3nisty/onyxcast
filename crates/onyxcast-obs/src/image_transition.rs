//! The image transition (`docs/concept.md` §5.9): the user's own picture or
//! GIF comes over the scene, the scene changes beneath it, and it goes
//! again. What the Stinger is for videos, this is for pictures.
//!
//! A libobs transition source like Fade. A private `image_source` holds the
//! picture and a private `ffmpeg_source` the sound, both active only while
//! they are needed. For each frame the two scenes are blended as pictures
//! and the user's picture is drawn over them where `image_plan.rs` says.
//! Without a picture (none chosen, the file is gone or broken) the scenes
//! simply fade.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

use crate::gif_length::{Gif, read_gif};
use crate::image_plan::{Flights, Movement, Style};
use crate::move_transition::{
    SourceRef, Target, crossfade, cstring, dim, draw_picture, draw_textured, mix_a, mix_b, scaler,
    scenes_space, set_base_size, set_blending, turned,
};
use crate::{Context, Data, Source};

/// The transition's type id.
pub const IMAGE_TRANSITION: &str = "onyxcast_image_transition";

/// The files it can show, by their extensions.
pub const PICTURE_EXTENSIONS: &[&str] = &["png", "webp", "gif", "jpg", "jpeg", "bmp", "tga"];
const SOUND_EXTENSIONS: &[&str] = &["wav", "mp3", "ogg", "flac", "m4a", "aac"];

const FILE: &CStr = c"file";
const MOVEMENT: &CStr = c"movement";
const PICTURES: &CStr = c"pictures";
const SPIN: &CStr = c"spin";
const SIZE: &CStr = c"size";
const ONCE: &CStr = c"once";
const LENGTH: &CStr = c"length";
const CHANGE: &CStr = c"change";
const SCENES: &CStr = c"scenes";
const SOUND: &CStr = c"sound";
const VOLUME: &CStr = c"volume";

const ONE: &CStr = c"one";
const MANY: &CStr = c"many";
const CROSSFADE: &CStr = c"crossfade";
const CUT: &CStr = c"cut";

/// How long it takes when nothing else is set: long enough to see what
/// flies by.
const DEFAULT_LENGTH_MS: i32 = 1000;
const LENGTHS_MS: std::ops::RangeInclusive<i32> = 200..=5000;
/// A GIF may take longer when it plays once, as long as any transition.
const ONCE_MS: std::ops::RangeInclusive<u64> = 50..=20_000;

/// The transition's texts, in the UI's language.
#[derive(Debug, Clone, Copy)]
pub struct ImageTransitionTexts<'a> {
    /// The type's name.
    pub name: &'a str,
    pub file: &'a str,
    /// What the file dialog calls the files.
    pub pictures_filter: &'a str,
    pub sounds_filter: &'a str,
    /// Shown while there is no picture, and why.
    pub no_file: &'a str,
    pub missing_file: &'a str,
    pub broken_file: &'a str,
    pub movement: &'a str,
    /// From the left, the right, the top, the bottom; growing and
    /// shrinking; growing on; fading.
    pub movements: [&'a str; 7],
    pub pictures: &'a str,
    pub one: &'a str,
    pub many: &'a str,
    pub spin: &'a str,
    pub size: &'a str,
    /// A GIF plays once and sets the length.
    pub once: &'a str,
    pub length: &'a str,
    pub change: &'a str,
    pub scenes: &'a str,
    pub crossfade: &'a str,
    pub cut: &'a str,
    pub sound: &'a str,
    pub missing_sound: &'a str,
    pub volume: &'a str,
}

struct Texts {
    name: CString,
    file: CString,
    file_filter: CString,
    sound_filter: CString,
    no_file: CString,
    missing_file: CString,
    broken_file: CString,
    movement: CString,
    movements: [CString; Movement::ALL.len()],
    pictures: CString,
    one: CString,
    many: CString,
    spin: CString,
    size: CString,
    once: CString,
    length: CString,
    change: CString,
    scenes: CString,
    crossfade: CString,
    cut: CString,
    sound: CString,
    missing_sound: CString,
    volume: CString,
}

/// The texts in use, never freed (see the Move transition's).
static TEXTS: AtomicPtr<Texts> = AtomicPtr::new(std::ptr::null_mut());

fn texts() -> Option<&'static Texts> {
    // SAFETY: null or a leaked box from `set_texts`, never changed or freed.
    unsafe { TEXTS.load(Ordering::Acquire).as_ref() }
}

/// A file dialog filter as Qt writes it: `"Pictures (*.png *.gif)"`.
pub(crate) fn file_filter(name: &str, extensions: &[&str]) -> CString {
    let patterns: Vec<String> = extensions.iter().map(|e| format!("*.{e}")).collect();
    cstring(&format!(
        "{} ({})",
        name.replace(['(', ')', ';'], ""),
        patterns.join(" ")
    ))
}

fn set_texts(t: &ImageTransitionTexts<'_>) {
    let texts = Box::leak(Box::new(Texts {
        name: cstring(t.name),
        file: cstring(t.file),
        file_filter: file_filter(t.pictures_filter, PICTURE_EXTENSIONS),
        sound_filter: file_filter(t.sounds_filter, SOUND_EXTENSIONS),
        no_file: cstring(t.no_file),
        missing_file: cstring(t.missing_file),
        broken_file: cstring(t.broken_file),
        movement: cstring(t.movement),
        movements: t.movements.map(cstring),
        pictures: cstring(t.pictures),
        one: cstring(t.one),
        many: cstring(t.many),
        spin: cstring(t.spin),
        size: cstring(t.size),
        once: cstring(t.once),
        length: cstring(t.length),
        change: cstring(t.change),
        scenes: cstring(t.scenes),
        crossfade: cstring(t.crossfade),
        cut: cstring(t.cut),
        sound: cstring(t.sound),
        missing_sound: cstring(t.missing_sound),
        volume: cstring(t.volume),
    }));
    TEXTS.store(texts, Ordering::Release);
}

impl Context {
    /// Registers the image transition. Do it before a collection is loaded.
    pub fn register_image_transition(&self, texts: &ImageTransitionTexts<'_>) {
        set_texts(texts);
        // libobs is running while `self` lives.
        register();
    }

    /// Changes the image transition's texts, after the UI's language did.
    pub fn set_image_transition_texts(&self, texts: &ImageTransitionTexts<'_>) {
        set_texts(texts);
    }
}

/// The settings for a new image transition that shows `file`: a GIF of a
/// length that suits a transition plays once, a longer or shorter one runs
/// as long as a still would.
pub fn image_transition_settings(file: &str) -> Data {
    let length = is_gif(file)
        .then(|| gif_file(file))
        .flatten()
        .and_then(|gif| gif.length_ms);
    let once = length.is_none_or(|ms| (300..=5000).contains(&ms));
    Data::new()
        .set_string("file", &file.replace('\0', ""))
        .set_bool("once", once)
}

/// Whether libobs reads `file` as a GIF. It goes by the name: a GIF called
/// anything else is a still.
pub(crate) fn is_gif(file: &str) -> bool {
    let end = file.len().saturating_sub(4);
    file.get(end..)
        .is_some_and(|e| e.eq_ignore_ascii_case(".gif"))
}

/// The GIF `file`; `None` if it isn't there or libobs can't load it.
pub(crate) fn gif_file(file: &str) -> Option<Gif> {
    read_gif(&std::fs::read(file).ok()?)
}

impl Source {
    /// Whether this image transition has a picture it can show; `None` for
    /// any other source.
    pub fn image_transition_ready(&self) -> Option<bool> {
        let picture = instance_of(self)?.state().picture.child();
        Some(picture.is_some_and(|p| size_of(&p).is_some()))
    }
}

/// Gets the picture and sound that `changes` ask for ready, before libobs
/// passes them on: it does so on the graphics thread, where reading a large
/// GIF would stop the stream's picture. Does nothing for other sources.
///
/// Keep the result until libobs has the changes: the graphics thread may
/// still be busy with older ones and would go back to them.
pub(crate) fn before_update<'a>(source: &'a Source, changes: &Data) -> Option<MutexGuard<'a, ()>> {
    let instance = instance_of(source)?;
    let updating = instance.updating.lock().unwrap_or_else(|e| e.into_inner());
    let settings = Data::new();
    // SAFETY: the source and all data objects are live; the current
    // settings are a new reference released here.
    unsafe {
        get_defaults(settings.as_ptr());
        let current = sys::obs_source_get_settings(source.as_ptr());
        sys::obs_data_apply(settings.as_ptr(), current);
        sys::obs_data_release(current);
        sys::obs_data_apply(settings.as_ptr(), changes.as_ptr());
        instance.apply(settings.as_ptr());
    }
    Some(updating)
}

/// The instance behind an image transition; `None` for any other source.
fn instance_of(source: &Source) -> Option<&Instance> {
    // SAFETY: the source is live, and its instance lives as long. The data
    // of a source of our type is an Instance (null if its creation failed).
    unsafe {
        let id = sys::obs_source_get_id(source.as_ptr());
        if id.is_null() || CStr::from_ptr(id).to_bytes() != IMAGE_TRANSITION.as_bytes() {
            return None;
        }
        let data = sys::obs_obj_get_data(source.as_ptr().cast());
        data.cast::<Instance>().as_ref()
    }
}

fn register() {
    // libobs keeps a pointer to the id: it lives as long as the program.
    let id = Box::leak(cstring(IMAGE_TRANSITION).into_boxed_c_str());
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
        enum_active_sources: Some(enum_active),
        enum_all_sources: Some(enum_all),
        transition_start: Some(transition_start),
        transition_stop: Some(transition_stop),
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is valid for
    // the call and libobs copies it; the id is leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

/// One transition (`data` in the callbacks). libobs calls in from the core
/// thread (settings, start), the audio thread (sound, stop) and the
/// graphics thread, so it is only used shared.
struct Instance {
    /// The transition source itself. Not a reference: it owns this
    /// instance and outlives it.
    source: *mut sys::obs_source_t,
    /// Held while new settings are taken over. The graphics thread only
    /// tries to lock it, so it never waits for a file.
    updating: Mutex<()>,
    /// Only locked for a moment. Never while a source is made or released:
    /// that waits for the graphics thread, which may wait for this.
    state: Mutex<State>,
    /// The graphics thread's own. Always `try_lock`ed: a source that shows
    /// the program inside the program would ask for it a second time.
    gpu: Mutex<Gpu>,
}

#[derive(Default)]
struct State {
    style: Style,
    picture: Part,
    /// How long the picture plays, if it is an animated GIF.
    gif_ms: Option<u64>,
    /// The picture's GIF has to start over: taken off for a frame, which
    /// makes libobs' image source rewind it, then put back.
    rewind: bool,
    sound: Part,
    run: Run,
}

/// A source that belongs to the transition: its picture or its sound.
#[derive(Default)]
struct Part {
    /// The file wanted, "" for none. The source may still be on its way.
    file: String,
    source: Option<SourceRef>,
    /// Whether it counts as shown wherever the transition is.
    on: bool,
}

/// The run going on, or the last one.
#[derive(Default)]
struct Run {
    going: bool,
    /// Tells runs apart.
    number: u64,
    flights: Flights,
    /// It took over from an unfinished run, whose last frame is the old
    /// scene of this one.
    from_frozen: bool,
    last: Option<LastFrame>,
    /// Frames since libobs said that nothing is running any more.
    idle: u32,
    /// Frames since nothing shows the transition any more.
    hidden: u32,
}

#[derive(Clone, Copy)]
struct LastFrame {
    t: f32,
    /// How much of the new scene showed.
    mix: f32,
    at: Instant,
}

/// A frame older than this wasn't interrupted by the start that finds it:
/// the transition was off the program for a while.
const INTERRUPTED: Duration = Duration::from_millis(300);

impl Part {
    /// A reference of its own to the source.
    fn child(&self) -> Option<SourceRef> {
        let raw = self.source.as_ref()?.0;
        // SAFETY: we hold a reference, so the source is live; the result is
        // a new reference or null.
        SourceRef::take(unsafe { sys::obs_source_get_ref(raw) })
    }

    /// Counts it as shown by `parent`, or not any more.
    fn switch(&mut self, parent: *mut sys::obs_source_t, on: bool) {
        let Some(source) = &self.source else {
            self.on = false;
            return;
        };
        if on == self.on {
            return;
        }
        // SAFETY: both sources are live. This only counts references; the
        // sources notice at their next frame.
        unsafe {
            if on {
                self.on = sys::obs_source_add_active_child(parent, source.0);
            } else {
                self.on = false;
                sys::obs_source_remove_active_child(parent, source.0);
            }
        }
    }

    /// Puts another source in; returns the old one, to drop it once the
    /// state isn't locked any more.
    fn replace(
        &mut self,
        parent: *mut sys::obs_source_t,
        new: Option<SourceRef>,
    ) -> Option<SourceRef> {
        let on = self.on;
        self.switch(parent, false);
        let old = std::mem::replace(&mut self.source, new);
        self.switch(parent, on);
        old
    }
}

/// The size of a picture that can be drawn.
fn size_of(picture: &SourceRef) -> Option<(u32, u32)> {
    // SAFETY: the source is live.
    let size = unsafe {
        (
            sys::obs_source_get_width(picture.0),
            sys::obs_source_get_height(picture.0),
        )
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// Makes a source of our own; `None` without a file.
fn make(id: &CStr, name: &CStr, file: &str, settings: Data) -> Option<SourceRef> {
    if file.is_empty() {
        return None;
    }
    // SAFETY: libobs runs while a transition lives; strings and settings are
    // valid for the call, which returns a new reference or null.
    SourceRef::take(unsafe {
        sys::obs_source_create_private(id.as_ptr(), name.as_ptr(), settings.as_ptr())
    })
}

/// A text of the settings; "" if there is none.
///
/// # Safety
/// `settings` must be live.
unsafe fn string(settings: *mut sys::obs_data_t, key: &CStr) -> String {
    // SAFETY: per the contract; libobs returns a NUL-terminated string it
    // owns, copied here.
    unsafe {
        let raw = sys::obs_data_get_string(settings, key.as_ptr());
        if raw.is_null() {
            return String::new();
        }
        CStr::from_ptr(raw).to_string_lossy().into_owned()
    }
}

impl Instance {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the settings over; loads the files that are new on this thread.
    ///
    /// # Safety
    /// `settings` must be live.
    unsafe fn apply(&self, settings: *mut sys::obs_data_t) {
        // SAFETY: per the contract.
        let (movement, pictures, scenes, file, sound) = unsafe {
            (
                string(settings, MOVEMENT),
                string(settings, PICTURES),
                string(settings, SCENES),
                string(settings, FILE),
                string(settings, SOUND),
            )
        };
        // SAFETY: per the contract.
        let (spin, size, change, once, length, volume) = unsafe {
            (
                sys::obs_data_get_bool(settings, SPIN.as_ptr()),
                sys::obs_data_get_int(settings, SIZE.as_ptr()),
                sys::obs_data_get_int(settings, CHANGE.as_ptr()),
                sys::obs_data_get_bool(settings, ONCE.as_ptr()),
                sys::obs_data_get_int(settings, LENGTH.as_ptr()),
                sys::obs_data_get_int(settings, VOLUME.as_ptr()),
            )
        };
        let style = Style {
            movement: (Movement::ALL.into_iter())
                .find(|m| m.key() == movement)
                .unwrap_or_default(),
            many: pictures.as_bytes() == MANY.to_bytes(),
            spin,
            size: size.clamp(10, 300) as f32 / 100.0,
            change: change.clamp(5, 95) as f32 / 100.0,
            cut: scenes.as_bytes() == CUT.to_bytes(),
        };

        let (new_picture, new_sound) = {
            let mut state = self.state();
            state.style = style;
            let picture = state.picture.file != file;
            let sound_changed = state.sound.file != sound;
            state.picture.file.clone_from(&file);
            state.sound.file.clone_from(&sound);
            (picture, sound_changed)
        };
        if new_picture {
            let gif = is_gif(&file).then(|| gif_file(&file));
            // A damaged GIF would hang libobs.
            let source = if gif == Some(None) {
                None
            } else {
                make(
                    c"image_source",
                    c"Transition picture",
                    &file,
                    Data::new().set_string("file", &file),
                )
            };
            let gif_ms = gif.flatten().and_then(|gif| gif.length_ms);
            let mut state = self.state();
            // Another thread may have been told of another file meanwhile.
            let old = if state.picture.file == file {
                state.gif_ms = gif_ms;
                state.rewind = false;
                state.picture.replace(self.source, source)
            } else {
                source
            };
            drop(state);
            drop(old);
        }
        if new_sound {
            let source = make(
                c"ffmpeg_source",
                c"Transition sound",
                &sound,
                Data::new()
                    .set_bool("is_local_file", true)
                    .set_string("local_file", &sound)
                    .set_bool("looping", false)
                    .set_bool("restart_on_activate", true)
                    .set_bool("log_changes", false),
            );
            let mut state = self.state();
            let old = if state.sound.file == sound {
                // A new sound doesn't start in the middle of a transition.
                state.sound.switch(self.source, false);
                state.sound.replace(self.source, source)
            } else {
                source
            };
            drop(state);
            drop(old);
        }

        let state = self.state();
        let sound = state.sound.child();
        let gif_ms = state.gif_ms.filter(|_| once);
        drop(state);
        let ms = match gif_ms {
            Some(ms) => u32::try_from(ms.clamp(*ONCE_MS.start(), *ONCE_MS.end())),
            None => u32::try_from(
                length.clamp(i64::from(*LENGTHS_MS.start()), i64::from(*LENGTHS_MS.end())),
            ),
        };
        // SAFETY: the transition and the sound are live.
        unsafe {
            if let Some(sound) = sound {
                sys::obs_source_set_volume(sound.0, volume.clamp(0, 100) as f32 / 100.0);
            }
            sys::obs_transition_enable_fixed(
                self.source,
                true,
                ms.unwrap_or(DEFAULT_LENGTH_MS as u32),
            );
        }
    }

    /// What there is to say about the chosen file, if it can't be shown.
    fn problem<'t>(&self, file: &str, texts: &'t Texts) -> Option<&'t CStr> {
        if file.is_empty() {
            return Some(&texts.no_file);
        }
        if !Path::new(file).is_file() {
            return Some(&texts.missing_file);
        }
        let state = self.state();
        if state.picture.file != file {
            // Still loading.
            return None;
        }
        let picture = state.picture.child();
        drop(state);
        (picture.and_then(|p| size_of(&p)).is_none()).then_some(&texts.broken_file)
    }
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    texts().map_or(c"Own animation".as_ptr(), |t| t.name.as_ptr())
}

unsafe extern "C" fn get_defaults(settings: *mut sys::obs_data_t) {
    let movement = cstring(Movement::default().key());
    // SAFETY: settings is live for the call; libobs copies the strings.
    unsafe {
        let text = |key: &CStr, value: &CStr| {
            sys::obs_data_set_default_string(settings, key.as_ptr(), value.as_ptr());
        };
        text(FILE, c"");
        text(MOVEMENT, &movement);
        text(PICTURES, ONE);
        text(SCENES, CROSSFADE);
        text(SOUND, c"");
        sys::obs_data_set_default_bool(settings, SPIN.as_ptr(), false);
        sys::obs_data_set_default_bool(settings, ONCE.as_ptr(), true);
        let int = |key: &CStr, value: i64| {
            sys::obs_data_set_default_int(settings, key.as_ptr(), value);
        };
        int(SIZE, 100);
        int(LENGTH, i64::from(DEFAULT_LENGTH_MS));
        int(CHANGE, 50);
        int(VOLUME, 100);
    }
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut sys::obs_properties_t {
    // SAFETY: a new properties object, which libobs takes over.
    let props = unsafe { sys::obs_properties_create() };
    let Some(texts) = texts() else {
        return props;
    };
    // Null when libobs asks for the type's properties without a source.
    // SAFETY: else data is our Instance, used shared.
    let instance = unsafe { data.cast::<Instance>().as_ref() };
    let (file, sound, once) = instance.map_or_else(Default::default, |i| {
        // SAFETY: the source is live; the settings are a new reference
        // released here.
        unsafe {
            let settings = sys::obs_source_get_settings(i.source);
            let read = (
                string(settings, FILE),
                string(settings, SOUND),
                sys::obs_data_get_bool(settings, ONCE.as_ptr()),
            );
            sys::obs_data_release(settings);
            read
        }
    });
    let gif = instance.is_some_and(|i| i.state().gif_ms.is_some());

    // SAFETY: props is live and ours until returned; all strings are valid
    // for the calls and libobs copies them.
    unsafe {
        let path = |key: &CStr, label: &CStr, filter: &CStr| {
            sys::obs_properties_add_path(
                props,
                key.as_ptr(),
                label.as_ptr(),
                sys::OBS_PATH_FILE,
                filter.as_ptr(),
                std::ptr::null(),
            );
        };
        let info = |key: &CStr, text: &CStr| {
            sys::obs_properties_add_text(props, key.as_ptr(), text.as_ptr(), sys::OBS_TEXT_INFO);
        };
        let list = |key: &CStr, label: &CStr, items: &[(&CStr, &CStr)]| {
            let list = sys::obs_properties_add_list(
                props,
                key.as_ptr(),
                label.as_ptr(),
                sys::OBS_COMBO_TYPE_LIST,
                sys::OBS_COMBO_FORMAT_STRING,
            );
            for (key, label) in items {
                sys::obs_property_list_add_string(list, label.as_ptr(), key.as_ptr());
            }
        };
        let slider = |key: &CStr, label: &CStr, min, max, step, suffix: &CStr| {
            let slider = sys::obs_properties_add_int_slider(
                props,
                key.as_ptr(),
                label.as_ptr(),
                min,
                max,
                step,
            );
            sys::obs_property_int_set_suffix(slider, suffix.as_ptr());
        };

        path(FILE, &texts.file, &texts.file_filter);
        if let Some(problem) = instance.and_then(|i| i.problem(&file, texts)) {
            info(c"file_problem", problem);
        }
        let keys = Movement::ALL.map(|m| cstring(m.key()));
        let movements: Vec<(&CStr, &CStr)> = (keys.iter().zip(&texts.movements))
            .map(|(key, label)| (key.as_c_str(), label.as_c_str()))
            .collect();
        list(MOVEMENT, &texts.movement, &movements);
        list(
            PICTURES,
            &texts.pictures,
            &[(ONE, &texts.one), (MANY, &texts.many)],
        );
        slider(SIZE, &texts.size, 10, 300, 5, c"%");
        sys::obs_properties_add_bool(props, SPIN.as_ptr(), texts.spin.as_ptr());
        if gif {
            sys::obs_properties_add_bool(props, ONCE.as_ptr(), texts.once.as_ptr());
        }
        if !(gif && once) {
            let (min, max) = (*LENGTHS_MS.start(), *LENGTHS_MS.end());
            slider(LENGTH, &texts.length, min, max, 50, c"ms");
        }
        slider(CHANGE, &texts.change, 5, 95, 1, c"%");
        list(
            SCENES,
            &texts.scenes,
            &[(CROSSFADE, &texts.crossfade), (CUT, &texts.cut)],
        );
        path(SOUND, &texts.sound, &texts.sound_filter);
        if !sound.is_empty() {
            if !Path::new(&sound).is_file() {
                info(c"sound_problem", &texts.missing_sound);
            }
            slider(VOLUME, &texts.volume, 0, 100, 1, c"%");
        }
    }
    props
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        source,
        updating: Mutex::default(),
        state: Mutex::default(),
        gpu: Mutex::default(),
    });
    // SAFETY: settings is live for the call.
    unsafe { instance.apply(settings) };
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
    // The picture and the sound go with the state.
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    // Taken: newer settings are on their way, and libobs calls again.
    let _updating = match instance.updating.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    // SAFETY: settings is live.
    unsafe { instance.apply(settings) };
}

/// Calls `callback` with the parts `pick` chooses.
///
/// # Safety
/// `data` must be an [`Instance`], `callback` and `param` what libobs
/// passed to an enumeration.
unsafe fn enumerate(
    data: *mut c_void,
    callback: sys::obs_source_enum_proc_t,
    param: *mut c_void,
    pick: impl Fn(&Part) -> bool,
) {
    // SAFETY: per the contract.
    let instance = unsafe { &*data.cast::<Instance>() };
    let Some(callback) = callback else {
        return;
    };
    let parts = {
        let state = instance.state();
        [&state.picture, &state.sound].map(|part| part.child().filter(|_| pick(part)))
    };
    for part in parts.iter().flatten() {
        // SAFETY: per the contract; the parts are live.
        unsafe { callback(instance.source, part.0, param) };
    }
}

unsafe extern "C" fn enum_active(
    data: *mut c_void,
    callback: sys::obs_source_enum_proc_t,
    param: *mut c_void,
) {
    // SAFETY: as libobs called.
    unsafe { enumerate(data, callback, param, |part| part.on) };
}

unsafe extern "C" fn enum_all(
    data: *mut c_void,
    callback: sys::obs_source_enum_proc_t,
    param: *mut c_void,
) {
    // SAFETY: as libobs called.
    unsafe { enumerate(data, callback, param, |_| true) };
}

unsafe extern "C" fn transition_start(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let mut state = instance.state();
    let state = &mut *state;
    let last = (state.run.last).filter(|last| state.run.going && last.at.elapsed() < INTERRUPTED);
    let (flights, new) = last.map_or((Flights::default(), true), |last| {
        state.run.flights.interrupted(&state.style, last.t)
    });
    state.run = Run {
        going: true,
        number: state.run.number.wrapping_add(1),
        flights,
        from_frozen: last.is_some_and(|last| last.mix < 1.0),
        last: None,
        idle: 0,
        hidden: 0,
    };
    if !state.picture.on {
        // libobs' image source rewinds a GIF when it is shown.
        state.picture.switch(instance.source, true);
        state.rewind = false;
    } else if new && state.gif_ms.is_some() {
        state.rewind = true;
    }
    if new {
        match &state.sound.source {
            // SAFETY: the sound is live.
            Some(sound) if state.sound.on => unsafe { sys::obs_source_media_restart(sound.0) },
            // It starts when it is shown.
            _ => state.sound.switch(instance.source, true),
        }
    }
}

unsafe extern "C" fn transition_stop(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    instance.stopped(&mut instance.state());
}

impl Instance {
    /// The run is over. The sound rings out (see `video_tick`).
    fn stopped(&self, state: &mut State) {
        state.run.going = false;
        state.run.last = None;
        state.run.flights = Flights::default();
        state.rewind = false;
        state.picture.switch(self.source, false);
    }
}

unsafe extern "C" fn video_tick(data: *mut c_void, _seconds: f32) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    {
        let mut state = instance.state();
        let state = &mut *state;
        // A switch without a transition ends a run without telling us. A
        // start is told a moment before it counts as running.
        // SAFETY: the transition is live.
        if state.run.going && !unsafe { sys::obs_transition_is_active(instance.source) } {
            state.run.idle += 1;
            if state.run.idle > 2 {
                instance.stopped(state);
            }
        } else {
            state.run.idle = 0;
        }
        // Taken off the program on the way: its sound mustn't start over
        // when it is back there. A start may come just before it is shown.
        // SAFETY: the transition is live.
        if unsafe { sys::obs_source_showing(instance.source) } {
            state.run.hidden = 0;
        } else {
            state.run.hidden = state.run.hidden.saturating_add(1);
            if state.run.hidden > 5 {
                state.sound.switch(instance.source, false);
            }
        }
        if state.rewind {
            let on = !state.picture.on;
            state.picture.switch(instance.source, on);
            state.rewind = !on;
        }
        if let Some(sound) = &state.sound.source
            && state.sound.on
            && !state.run.going
        {
            // SAFETY: the sound is live.
            let played = unsafe { sys::obs_source_media_get_state(sound.0) };
            if !matches!(
                played,
                sys::OBS_MEDIA_STATE_PLAYING
                    | sys::OBS_MEDIA_STATE_OPENING
                    | sys::OBS_MEDIA_STATE_BUFFERING
            ) {
                state.sound.switch(instance.source, false);
            }
        }
    }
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

unsafe extern "C" fn color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: data is our Instance; the rest is passed on as libobs gave it.
    unsafe { scenes_space((*data.cast::<Instance>()).source, count, preferred) }
}

// --- Sound ------------------------------------------------------------------

/// Adds a tick of `sound` to the same stretch of `out`. The sound starts
/// `later` samples after it; if that is negative, `out` moves back so that
/// it starts with the sound.
fn add_sound(out: &mut [f32], sound: &[f32], later: isize) {
    let by = later.unsigned_abs().min(out.len());
    if later < 0 {
        let kept = out.len() - by;
        out.copy_within(..kept, by);
        out[..by].fill(0.0);
    }
    let at = if later > 0 { by } else { 0 };
    for (out, sound) in out[at..].iter_mut().zip(sound) {
        *out += sound;
    }
}

/// How many samples `ts` is after `base` (both in ns).
fn samples_between(base: u64, ts: u64, sample_rate: usize) -> isize {
    let ns = i128::from(ts) - i128::from(base);
    let samples = ns * sample_rate as i128 / 1_000_000_000;
    isize::try_from(samples).unwrap_or(isize::MAX)
}

// The scenes' sound crossfades as Move's does; the transition's own is added
// to it, also after the transition until it has played.
unsafe extern "C" fn audio_render(
    data: *mut c_void,
    ts_out: *mut u64,
    audio: *mut sys::obs_source_audio_mix,
    mixers: u32,
    channels: usize,
    sample_rate: usize,
) -> bool {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let sound = {
        let state = instance.state();
        state.sound.child().filter(|_| state.sound.on)
    };
    // SAFETY: the transition is live; the rest is passed on as libobs gave it.
    let scenes = unsafe {
        sys::obs_transition_audio_render(
            instance.source,
            ts_out,
            audio,
            mixers,
            channels,
            sample_rate,
            Some(mix_a),
            Some(mix_b),
        )
    };
    let Some(sound) = sound else {
        return scenes;
    };
    // SAFETY: the sound is live. libobs renders it before the transition,
    // on this thread, so its buffers hold this tick. Each buffer has a tick
    // of samples for each of `channels`, for ours and for `audio`, and they
    // belong to different sources.
    unsafe {
        let ts = sys::obs_source_get_audio_timestamp(sound.0);
        if sys::obs_source_audio_pending(sound.0) || ts == 0 {
            return scenes;
        }
        let later = if scenes {
            samples_between(*ts_out, ts, sample_rate)
        } else {
            0
        };
        *ts_out = if scenes { ts.min(*ts_out) } else { ts };
        let mut own = sys::obs_source_audio_mix::default();
        sys::obs_source_get_audio_mix(sound.0, &mut own);
        let len = sys::AUDIO_OUTPUT_FRAMES as usize;
        for (mix, (to, from)) in (*audio).output.iter().zip(&own.output).enumerate() {
            if mixers & (1 << mix) == 0 {
                continue;
            }
            for (to, from) in to.data.iter().zip(&from.data).take(channels) {
                if !to.is_null() && !from.is_null() {
                    add_sound(
                        std::slice::from_raw_parts_mut(*to, len),
                        std::slice::from_raw_parts(*from, len),
                        later,
                    );
                }
            }
        }
    }
    true
}

// --- Drawing ----------------------------------------------------------------

/// The transition's textures. Made, used and freed inside the graphics
/// context only; kept from frame to frame while a transition runs.
#[derive(Default)]
struct Gpu {
    /// The scenes as last shown, without the picture.
    scenes: Target,
    /// The same of the run this one interrupted.
    frozen: Target,
    /// The new scene on its own while they crossfade.
    fading: Target,
    /// The user's picture.
    picture: Target,
    /// The run the textures belong to.
    run: u64,
    /// Frames drawn, to notice when a transition is over.
    frames: u32,
    drawn: Option<Instant>,
}

impl Gpu {
    fn targets(&mut self) -> [&mut Target; 4] {
        [
            &mut self.scenes,
            &mut self.frozen,
            &mut self.fading,
            &mut self.picture,
        ]
    }

    fn holds_any(&mut self) -> bool {
        self.targets().iter().any(|t| !t.raw.is_null())
    }

    /// # Safety
    /// Only inside the graphics context.
    unsafe fn free(&mut self) {
        for target in self.targets() {
            // SAFETY: per the contract; the texture is ours.
            unsafe { target.free() };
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
    let gpu = &mut *gpu;
    gpu.frames = gpu.frames.wrapping_add(1);
    gpu.drawn = Some(Instant::now());

    let (style, picture, flights, number, from_frozen) = {
        let state = instance.state();
        let run = &state.run;
        (
            state.style,
            state.picture.child(),
            run.flights.clone(),
            run.number,
            run.from_frozen,
        )
    };
    if gpu.run != number {
        gpu.run = number;
        if from_frozen {
            std::mem::swap(&mut gpu.scenes, &mut gpu.frozen);
        }
    }
    let picture = picture.and_then(|p| size_of(&p).map(|size| (p, size)));
    let mix = if picture.is_some() {
        flights.mix(&style, t)
    } else {
        t.clamp(0.0, 1.0)
    };

    // SAFETY: called by obs_transition_video_render inside the graphics
    // context, with the canvas mapped to the render target; the textures
    // are live for the call, the picture is a reference of our own. The
    // blend state is pushed and popped around our changes.
    unsafe {
        let mut old = a;
        if from_frozen {
            // Null if it was freed meanwhile, another size if the canvas
            // changed.
            let frozen = gpu.frozen.texture();
            if !frozen.is_null()
                && sys::gs_texture_get_width(frozen) == cx
                && sys::gs_texture_get_height(frozen) == cy
            {
                old = frozen;
            }
        }
        let scene = |texture| {
            set_blending(sys::OBS_BLEND_NORMAL);
            draw_picture(texture);
        };
        sys::gs_blend_state_push();
        crossfade(
            &mut gpu.scenes,
            &mut gpu.fading,
            [1.0 - mix, mix],
            (cx, cy),
            [!old.is_null() && mix < 1.0, !b.is_null() && mix > 0.0],
            || scene(old),
            || scene(b),
        );
        if let Some((picture, size)) = picture {
            for at in flights.at(t) {
                draw_flight(&mut gpu.picture, &style, at, (cx, cy), &picture, size);
            }
        }
        sys::gs_blend_state_pop();
    }

    let mut state = instance.state();
    if state.run.number == number {
        state.run.last = Some(LastFrame {
            t,
            mix,
            at: Instant::now(),
        });
    }
}

/// Larger pictures are drawn from a smaller copy; no canvas shows more.
const MAX_PICTURE: u32 = 4096;

/// Draws the picture, once or many times, where it is at `t` in its own
/// time.
///
/// # Safety
/// Only inside the graphics context, with the canvas mapped to the render
/// target; `picture` must be live. Changes the blend state.
unsafe fn draw_flight(
    target: &mut Target,
    style: &Style,
    t: f32,
    canvas: (u32, u32),
    picture: &SourceRef,
    size: (u32, u32),
) {
    let full = [size.0 as f32, size.1 as f32];
    let sprites = style.sprites(t, [canvas.0 as f32, canvas.1 as f32], full);
    let opacity = style.opacity(t);
    if sprites.is_empty() || opacity <= 0.0 {
        return;
    }
    let shrink = (MAX_PICTURE as f32 / full[0].max(full[1])).min(1.0);
    let inner = full.map(|v| (v * shrink).round().max(1.0));
    // One see-through pixel all around, so turned edges are smooth.
    let outer = inner.map(|v| v + 2.0);
    let texture_size = (outer[0] as u32, outer[1] as u32);
    // SAFETY: per the contract. The picture draws itself at 0,0 in the
    // current matrix. Matrix has libobs' layout and is copied; the effects
    // are libobs built-ins; matrix stack and linear-light setting are put
    // back.
    unsafe {
        let texture = target.render(texture_size, || {
            sys::gs_matrix_push();
            sys::gs_matrix_translate3f(1.0, 1.0, 0.0);
            sys::gs_matrix_scale3f(inner[0] / full[0], inner[1] / full[1], 1.0);
            let previous = sys::gs_set_linear_srgb(true);
            sys::obs_source_video_render(picture.0);
            sys::gs_set_linear_srgb(previous);
            sys::gs_matrix_pop();
            if opacity < 1.0 {
                dim(texture_size, opacity, sys::OBS_BLEND_NORMAL, true);
            }
        });
        let Some(texture) = texture else {
            return;
        };
        let previous = sys::gs_set_linear_srgb(true);
        set_blending(sys::OBS_BLEND_NORMAL);
        for sprite in &sprites {
            let scale = [sprite.size[0] / inner[0], sprite.size[1] / inner[1]];
            let (effect, technique) = scaler(sys::OBS_SCALE_BILINEAR, scale);
            if effect.is_null() {
                continue;
            }
            set_base_size(effect, outer);
            let half = [outer[0] * scale[0] / 2.0, outer[1] * scale[1] / 2.0];
            let matrix = turned(sprite.center, sprite.rotation);
            sys::gs_matrix_push();
            sys::gs_matrix_mul((&raw const matrix).cast());
            draw_textured(effect, technique, texture, || {
                for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    sys::gs_texcoord(x, y, 0);
                    sys::gs_vertex2f((x * 2.0 - 1.0) * half[0], (y * 2.0 - 1.0) * half[1]);
                }
            });
            sys::gs_matrix_pop();
        }
        sys::gs_set_linear_srgb(previous);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_name_every_extension() {
        let filter = file_filter("Pictures; (all)", &["png", "gif"]);
        assert_eq!(filter.to_str(), Ok("Pictures all (*.png *.gif)"));
    }

    #[test]
    fn sound_is_added_where_it_starts() {
        let mut out = [1.0, 2.0, 3.0, 4.0];
        add_sound(&mut out, &[10.0, 20.0, 30.0, 40.0], 0);
        assert_eq!(out, [11.0, 22.0, 33.0, 44.0]);
        let mut out = [1.0, 2.0, 3.0, 4.0];
        add_sound(&mut out, &[10.0, 20.0, 30.0, 40.0], 3);
        assert_eq!(out, [1.0, 2.0, 3.0, 14.0]);
        // It starts first: the scenes' sound keeps its time.
        let mut out = [1.0, 2.0, 3.0, 4.0];
        add_sound(&mut out, &[10.0, 20.0, 30.0, 40.0], -1);
        assert_eq!(out, [10.0, 21.0, 32.0, 43.0]);
        for far in [-9, 9, isize::MAX, isize::MIN] {
            add_sound(&mut out, &[0.0; 4], far);
        }
    }

    #[test]
    fn samples_from_timestamps() {
        assert_eq!(samples_between(1_000, 1_000, 48_000), 0);
        assert_eq!(samples_between(0, 10_000_000, 48_000), 480);
        assert_eq!(samples_between(10_000_000, 0, 48_000), -480);
        assert!(samples_between(0, u64::MAX, 48_000) > 0);
    }
}
