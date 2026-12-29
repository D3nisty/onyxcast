//! Source types written in Rust that show pictures Rust code draws, e.g.
//! the chat overlay.
//!
//! A [`FrameSourceType`] describes the type: its id and name, its settings
//! and how to make an instance. Each instance gets a [`FrameSink`] to hand
//! finished frames to, from any thread; the graphics thread uploads the
//! newest one to a texture and draws it. A type with `gpu` hands over what
//! a shader paints instead ([`FrameSink::paint`], [`FrameSink::visualize`]).

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use onyxcast_obs_sys as sys;

use crate::scenery::{self, Scenery};
use crate::visualizer::{self, Visualizer};

/// A straight-alpha RGBA picture, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// Where an instance puts its frames. Cheap to clone; any thread.
#[derive(Clone, Default)]
pub struct FrameSink(Arc<SinkInner>);

#[derive(Default)]
struct SinkInner {
    next: Mutex<Option<Frame>>,
    /// Of a type with `gpu`: what it shows.
    painted: Mutex<Option<Painted>>,
    /// The size of the newest frame, width in the high half.
    size: AtomicU64,
}

/// What a shader paints.
#[derive(Clone)]
enum Painted {
    Scenery(Scenery),
    /// Shared: it is looked up for every frame.
    Visualizer(Arc<Visualizer>),
}

impl FrameSink {
    /// Shows `frame` from the next video frame on. Frames of the wrong
    /// length are ignored.
    pub fn show(&self, frame: Frame) {
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.rgba.len() != expected {
            return;
        }
        let size = (u64::from(frame.width) << 32) | u64::from(frame.height);
        self.0.size.store(size, Ordering::Relaxed);
        if let Ok(mut next) = self.0.next.lock() {
            *next = Some(frame);
        }
    }

    /// Has the graphics card paint `scenery` from the next video frame on.
    /// Only for types with `gpu`; the others show nothing of it.
    pub fn paint(&self, scenery: Scenery) {
        let size = (scenery.width, scenery.height);
        self.set_painted(size, Painted::Scenery(scenery));
    }

    /// Has the graphics card paint what is heard from the next video frame
    /// on. Only for types with `gpu`, as [`FrameSink::paint`].
    pub fn visualize(&self, look: Visualizer) {
        let size = (look.width, look.height);
        self.set_painted(size, Painted::Visualizer(Arc::new(look)));
    }

    fn set_painted(&self, (width, height): (u32, u32), what: Painted) {
        let size = (u64::from(width) << 32) | u64::from(height);
        self.0.size.store(size, Ordering::Relaxed);
        if let Ok(mut painted) = self.0.painted.lock() {
            *painted = Some(what);
        }
    }

    fn painted(&self) -> Option<Painted> {
        self.0.painted.lock().ok()?.clone()
    }

    fn size(&self) -> (u32, u32) {
        let size = self.0.size.load(Ordering::Relaxed);
        ((size >> 32) as u32, size as u32)
    }

    fn take(&self) -> Option<Frame> {
        self.0.next.lock().ok()?.take()
    }
}

/// A source's settings, read-only, while libobs passes them in.
pub struct SettingsView<'a> {
    raw: *mut sys::obs_data_t,
    _life: std::marker::PhantomData<&'a ()>,
}

impl SettingsView<'_> {
    pub fn int(&self, name: &str) -> i64 {
        let name = cstring(name);
        // SAFETY: raw is the live settings object libobs passed to the
        // callback this view was made in; name is valid for the call.
        unsafe { sys::obs_data_get_int(self.raw, name.as_ptr()) }
    }

    pub fn bool(&self, name: &str) -> bool {
        let name = cstring(name);
        // SAFETY: as in `int`.
        unsafe { sys::obs_data_get_bool(self.raw, name.as_ptr()) }
    }

    pub fn string(&self, name: &str) -> String {
        let name = cstring(name);
        // SAFETY: as in `int`; libobs returns a NUL-terminated string the
        // settings own, copied before the call returns.
        unsafe {
            let raw = sys::obs_data_get_string(self.raw, name.as_ptr());
            if raw.is_null() {
                return String::new();
            }
            std::ffi::CStr::from_ptr(raw).to_string_lossy().into_owned()
        }
    }

    /// Of a [`Setting::Font`].
    pub fn font(&self, name: &str) -> FontChoice {
        let name = cstring(name);
        // SAFETY: as in `int`; libobs returns a reference of our own, which
        // is let go once the parts are copied.
        unsafe {
            let raw = sys::obs_data_get_obj(self.raw, name.as_ptr());
            if raw.is_null() {
                return FontChoice::default();
            }
            let font = SettingsView {
                raw,
                _life: std::marker::PhantomData,
            };
            let flags = font.int("flags");
            let has = |flag: u32| flags & i64::from(flag) != 0;
            let choice = FontChoice {
                family: font.string("face"),
                size: u32::try_from(font.int("size")).unwrap_or(0),
                bold: has(sys::OBS_FONT_BOLD),
                italic: has(sys::OBS_FONT_ITALIC),
                underline: has(sys::OBS_FONT_UNDERLINE),
                strikeout: has(sys::OBS_FONT_STRIKEOUT),
            };
            sys::obs_data_release(raw);
            choice
        }
    }
}

/// A font as sources save it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontChoice {
    pub family: String,
    pub size: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

/// One setting of a frame source type, as shown in Properties.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    /// A whole number with a slider.
    Int {
        name: &'static str,
        label: &'static str,
        min: i32,
        max: i32,
        step: i32,
        suffix: &'static str,
        default: i64,
    },
    Bool {
        name: &'static str,
        label: &'static str,
        default: bool,
    },
    /// A colour with opacity, stored like OBS: 0xAABBGGRR.
    Color {
        name: &'static str,
        label: &'static str,
        default: u32,
    },
    /// A colour without opacity, stored as 0xBBGGRR.
    Rgb {
        name: &'static str,
        label: &'static str,
        default: u32,
    },
    /// A font family with its size and style ([`SettingsView::font`]).
    Font {
        name: &'static str,
        label: &'static str,
        family: &'static str,
        size: u32,
    },
    /// One of the choices, each a number with its text.
    Number {
        name: &'static str,
        label: &'static str,
        choices: Vec<(i64, &'static str)>,
        default: i64,
    },
    /// A file, chosen with "Browse…"; `filter` like Qt's, e.g.
    /// `"Images (*.png *.gif);;All files (*.*)"`. Starts empty.
    Path {
        name: &'static str,
        label: &'static str,
        filter: &'static str,
    },
    /// One of `choices`, texts that are shown as they are (font names).
    List {
        name: &'static str,
        label: &'static str,
        choices: Vec<String>,
        default: &'static str,
    },
    /// One of the entries there are when the properties are opened, e.g.
    /// what runs right now. Starts empty.
    Live {
        name: &'static str,
        label: &'static str,
        choices: LiveChoices,
    },
    /// One of the choices, each a value with its text.
    Choice {
        name: &'static str,
        label: &'static str,
        choices: Vec<(&'static str, &'static str)>,
        default: &'static str,
    },
    /// Text to type in.
    Text {
        name: &'static str,
        label: &'static str,
        multiline: bool,
        default: &'static str,
    },
    /// Calls [`FrameSource::press`] with its name.
    Button {
        name: &'static str,
        label: &'static str,
    },
    /// A text to read, nothing to set.
    Info {
        name: &'static str,
        text: &'static str,
    },
}

impl Setting {
    /// Its key in the source's settings.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Int { name, .. }
            | Self::Bool { name, .. }
            | Self::Color { name, .. }
            | Self::Rgb { name, .. }
            | Self::Font { name, .. }
            | Self::Number { name, .. }
            | Self::Path { name, .. }
            | Self::List { name, .. }
            | Self::Live { name, .. }
            | Self::Choice { name, .. }
            | Self::Text { name, .. }
            | Self::Button { name, .. }
            | Self::Info { name, .. } => name,
        }
    }
}

/// Gives the entries of [`Setting::Live`]: each value with its text.
#[derive(Debug, Clone, Copy)]
pub struct LiveChoices(pub fn() -> Vec<(String, String)>);

/// The entries aren't part of a type's texts.
impl PartialEq for LiveChoices {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// An instance of a frame source type.
pub trait FrameSource: Send {
    /// The settings changed; also called once right after creation.
    fn update(&mut self, settings: &SettingsView<'_>);

    /// It is on the program from now on, or no longer.
    fn live(&mut self, _live: bool) {}

    /// It can be seen from now on, on the program or in a preview, or no
    /// longer.
    fn seen(&mut self, _seen: bool) {}

    /// The [`Setting::Button`] called `name` was pressed.
    fn press(&mut self, _name: &str) {}
}

type Create = dyn Fn(FrameSink) -> Box<dyn FrameSource> + Send + Sync;

/// A source type whose instances draw their own pictures.
#[derive(Clone)]
pub struct FrameSourceType {
    /// The libobs type id, e.g. `"onyxcast_chat"`. One that ends in `_v2`,
    /// `_v3` … is a later version of the type without it, as libobs has them.
    pub id: &'static str,
    /// The name shown to the user.
    pub name: &'static str,
    pub settings: Vec<Setting>,
    /// Whether the setting of this name has no effect with these settings,
    /// so Properties leaves it out. `None`: all are always shown.
    pub hides: Option<fn(&SettingsView<'_>, &str) -> bool>,
    /// Its instances use [`FrameSink::paint`] or [`FrameSink::visualize`],
    /// not [`FrameSink::show`].
    pub gpu: bool,
    /// Half see-through edges are mixed by light, as OBS' own Text source
    /// has it, rather than by the numbers of the colours.
    pub linear: bool,
    pub create: Arc<Create>,
}

/// Two are the same if the user sees the same.
impl PartialEq for FrameSourceType {
    fn eq(&self, other: &Self) -> bool {
        (self.id, self.name) == (other.id, other.name) && self.settings == other.settings
    }
}

impl std::fmt::Debug for FrameSourceType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameSourceType")
            .field("id", &self.id)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// What libobs keeps for a registered type (`type_data`); lives until
/// libobs frees it at shutdown.
struct TypeData {
    id: &'static str,
    hides: Option<fn(&SettingsView<'_>, &str) -> bool>,
    gpu: bool,
    create: Arc<Create>,
}

/// A type's name and settings as libobs shows them.
struct Shown {
    name: CString,
    settings: Vec<(Setting, CString, CString, CString)>,
}

/// What each registered type shows now, by its id. libobs keeps the
/// pointers it gets, so these are never freed: a language change leaves the
/// old ones behind.
static SHOWN: LazyLock<Mutex<HashMap<&'static str, &'static Shown>>> =
    LazyLock::new(Mutex::default);

impl TypeData {
    fn shown(&self) -> Option<&'static Shown> {
        let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
        shown.get(self.id).copied()
    }
}

/// One instance (`data` in the callbacks). libobs may update it on one
/// thread while the graphics thread renders it, so it is only used shared.
struct Instance {
    /// libobs' own source, which outlives this.
    raw: *mut sys::obs_source_t,
    source: Mutex<Box<dyn FrameSource>>,
    sink: FrameSink,
    gpu: bool,
    /// Of a visualizer: what it hears while it is seen.
    stage: visualizer::Stage,
    texture: Mutex<Texture>,
}

/// The instance's texture; made, used and destroyed in the graphics context.
struct Texture {
    raw: *mut sys::gs_texture_t,
    size: (u32, u32),
}

// SAFETY: the texture pointer is only used inside the graphics context,
// which libobs lets one thread hold at a time; the Mutex orders access.
unsafe impl Send for Texture {}

/// Shows `kind`'s name and labels from now on.
pub(crate) fn set_texts(kind: &FrameSourceType) {
    let settings = (kind.settings.iter())
        .map(|s| {
            let (name, label, suffix) = match s {
                Setting::Int {
                    name,
                    label,
                    suffix,
                    ..
                } => (*name, *label, *suffix),
                Setting::Bool { name, label, .. }
                | Setting::Color { name, label, .. }
                | Setting::Rgb { name, label, .. }
                | Setting::Number { name, label, .. }
                | Setting::Live { name, label, .. }
                | Setting::Button { name, label }
                | Setting::Info { name, text: label } => (*name, *label, ""),
                // The filter goes where other settings keep their suffix.
                Setting::Path {
                    name,
                    label,
                    filter,
                } => (*name, *label, *filter),
                // And here the default.
                Setting::List {
                    name,
                    label,
                    default,
                    ..
                }
                | Setting::Choice {
                    name,
                    label,
                    default,
                    ..
                }
                | Setting::Text {
                    name,
                    label,
                    default,
                    ..
                }
                | Setting::Font {
                    name,
                    label,
                    family: default,
                    ..
                } => (*name, *label, *default),
            };
            (s.clone(), cstring(name), cstring(label), cstring(suffix))
        })
        .collect();
    let shown = Box::leak(Box::new(Shown {
        name: cstring(kind.name),
        settings,
    }));
    (SHOWN.lock().unwrap_or_else(PoisonError::into_inner)).insert(kind.id, shown);
}

/// Registers `kind` with libobs. Call after startup, before sources of the
/// type are created or loaded.
pub(crate) fn register(kind: &FrameSourceType) {
    set_texts(kind);
    let type_data = Box::into_raw(Box::new(TypeData {
        id: kind.id,
        hides: kind.hides,
        gpu: kind.gpu,
        create: kind.create.clone(),
    }));
    let (plain, version) = versioned(kind.id);
    // libobs keeps a pointer to the id: it lives as long as the program.
    let id = Box::leak(cstring(plain).into_boxed_c_str());
    // Without the second flag libobs draws a type with an effect of its own.
    let mut output_flags = sys::OBS_SOURCE_VIDEO;
    if kind.gpu {
        output_flags |= sys::OBS_SOURCE_CUSTOM_DRAW;
    }
    if kind.linear {
        output_flags |= sys::OBS_SOURCE_SRGB;
    }
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        version,
        type_: sys::OBS_SOURCE_TYPE_INPUT,
        output_flags,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_width: Some(get_width),
        get_height: Some(get_height),
        get_properties2: Some(get_properties),
        get_defaults2: Some(get_defaults),
        update: Some(update),
        activate: Some(activate),
        deactivate: Some(deactivate),
        show: Some(show),
        hide: Some(hide),
        video_render: Some(video_render),
        type_data: type_data.cast(),
        free_type_data: Some(free_type_data),
        icon_type: sys::OBS_ICON_TYPE_TEXT,
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is valid for
    // the call and libobs copies it. The id string and type_data stay
    // alive: the id is leaked, type_data is freed by free_type_data.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

/// An id without its version, and the version; 0 if it has none.
fn versioned(id: &str) -> (&str, u32) {
    id.rsplit_once("_v")
        .and_then(|(plain, version)| Some((plain, version.parse().ok()?)))
        .unwrap_or((id, 0))
}

unsafe extern "C" fn get_name(type_data: *mut c_void) -> *const c_char {
    // SAFETY: type_data is the TypeData registered with this type.
    let kind = unsafe { &*type_data.cast::<TypeData>() };
    (kind.shown()).map_or(c"".as_ptr(), |shown| shown.name.as_ptr())
}

unsafe extern "C" fn free_type_data(type_data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `register`; libobs frees it once.
    drop(unsafe { Box::from_raw(type_data.cast::<TypeData>()) });
}

unsafe extern "C" fn get_defaults(type_data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: type_data is our TypeData; settings is live for the call.
    unsafe {
        let Some(kind) = (*type_data.cast::<TypeData>()).shown() else {
            return;
        };
        for (setting, name, _, suffix) in &kind.settings {
            match setting {
                Setting::Int { default, .. } => {
                    sys::obs_data_set_default_int(settings, name.as_ptr(), *default);
                }
                Setting::Bool { default, .. } => {
                    sys::obs_data_set_default_bool(settings, name.as_ptr(), *default);
                }
                Setting::Number { default, .. } => {
                    sys::obs_data_set_default_int(settings, name.as_ptr(), *default);
                }
                Setting::Font { size, .. } => {
                    let font = sys::obs_data_create();
                    sys::obs_data_set_default_string(font, c"face".as_ptr(), suffix.as_ptr());
                    sys::obs_data_set_default_int(font, c"size".as_ptr(), i64::from(*size));
                    sys::obs_data_set_default_obj(settings, name.as_ptr(), font);
                    sys::obs_data_release(font);
                }
                Setting::Color { default, .. } | Setting::Rgb { default, .. } => {
                    sys::obs_data_set_default_int(settings, name.as_ptr(), i64::from(*default));
                }
                Setting::Path { .. } | Setting::Live { .. } => {
                    sys::obs_data_set_default_string(settings, name.as_ptr(), c"".as_ptr());
                }
                Setting::List { .. } | Setting::Choice { .. } | Setting::Text { .. } => {
                    sys::obs_data_set_default_string(settings, name.as_ptr(), suffix.as_ptr());
                }
                Setting::Button { .. } | Setting::Info { .. } => {}
            }
        }
    }
}

unsafe extern "C" fn get_properties(
    data: *mut c_void,
    type_data: *mut c_void,
) -> *mut sys::obs_properties_t {
    // SAFETY: type_data is our TypeData; libobs takes the new properties.
    unsafe {
        let type_data = &*type_data.cast::<TypeData>();
        let Some(kind) = type_data.shown() else {
            return std::ptr::null_mut();
        };
        let props = sys::obs_properties_create();
        for (setting, name, label, suffix) in &kind.settings {
            match setting {
                Setting::Int { min, max, step, .. } => {
                    let p = sys::obs_properties_add_int_slider(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        *min,
                        *max,
                        *step,
                    );
                    if !suffix.is_empty() {
                        sys::obs_property_int_set_suffix(p, suffix.as_ptr());
                    }
                }
                Setting::Bool { .. } => {
                    sys::obs_properties_add_bool(props, name.as_ptr(), label.as_ptr());
                }
                Setting::Color { .. } => {
                    sys::obs_properties_add_color_alpha(props, name.as_ptr(), label.as_ptr());
                }
                Setting::Rgb { .. } => {
                    sys::obs_properties_add_color(props, name.as_ptr(), label.as_ptr());
                }
                Setting::Font { .. } => {
                    sys::obs_properties_add_font(props, name.as_ptr(), label.as_ptr());
                }
                Setting::Number { choices, .. } => {
                    let list = sys::obs_properties_add_list(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_COMBO_TYPE_LIST,
                        sys::OBS_COMBO_FORMAT_INT,
                    );
                    for (value, text) in choices {
                        let text = cstring(text);
                        sys::obs_property_list_add_int(list, text.as_ptr(), *value);
                    }
                }
                Setting::Path { .. } => {
                    sys::obs_properties_add_path(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_PATH_FILE,
                        suffix.as_ptr(),
                        std::ptr::null(),
                    );
                }
                Setting::List { choices, .. } => {
                    let list = sys::obs_properties_add_list(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_COMBO_TYPE_LIST,
                        sys::OBS_COMBO_FORMAT_STRING,
                    );
                    for choice in choices {
                        let choice = cstring(choice);
                        sys::obs_property_list_add_string(list, choice.as_ptr(), choice.as_ptr());
                    }
                }
                Setting::Live { choices, .. } => {
                    let list = sys::obs_properties_add_list(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_COMBO_TYPE_LIST,
                        sys::OBS_COMBO_FORMAT_STRING,
                    );
                    for (value, text) in (choices.0)() {
                        let (value, text) = (cstring(&value), cstring(&text));
                        sys::obs_property_list_add_string(list, text.as_ptr(), value.as_ptr());
                    }
                }
                Setting::Choice { choices, .. } => {
                    let list = sys::obs_properties_add_list(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_COMBO_TYPE_LIST,
                        sys::OBS_COMBO_FORMAT_STRING,
                    );
                    for (value, text) in choices {
                        let (value, text) = (cstring(value), cstring(text));
                        sys::obs_property_list_add_string(list, text.as_ptr(), value.as_ptr());
                    }
                }
                Setting::Text { multiline, .. } => {
                    let kind = if *multiline {
                        sys::OBS_TEXT_MULTILINE
                    } else {
                        sys::OBS_TEXT_DEFAULT
                    };
                    sys::obs_properties_add_text(props, name.as_ptr(), label.as_ptr(), kind);
                }
                Setting::Info { .. } => {
                    sys::obs_properties_add_text(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        sys::OBS_TEXT_INFO,
                    );
                }
                Setting::Button { .. } => {
                    sys::obs_properties_add_button(
                        props,
                        name.as_ptr(),
                        label.as_ptr(),
                        Some(pressed),
                    );
                }
            }
        }
        // Asked without an instance (for a type's defaults), all are shown.
        if let (Some(hides), Some(instance)) = (type_data.hides, data.cast::<Instance>().as_ref()) {
            let settings = sys::obs_source_get_settings(instance.raw);
            let view = SettingsView {
                raw: settings,
                _life: std::marker::PhantomData,
            };
            for (setting, name, ..) in &kind.settings {
                if hides(&view, setting.name()) {
                    let property = sys::obs_properties_get(props, name.as_ptr());
                    sys::obs_property_set_visible(property, false);
                }
            }
            sys::obs_data_release(settings);
        }
        props
    }
}

/// A button of the properties; `data` is the source's instance.
unsafe extern "C" fn pressed(
    _props: *mut sys::obs_properties_t,
    property: *mut sys::obs_property_t,
    data: *mut c_void,
) -> bool {
    // SAFETY: libobs passes the pressed property, whose name it owns, and
    // the instance of the source it belongs to.
    let (name, instance) = unsafe {
        let name = std::ffi::CStr::from_ptr(sys::obs_property_name(property));
        (name.to_string_lossy(), &*data.cast::<Instance>())
    };
    if let Ok(mut source) = instance.source.lock() {
        source.press(&name);
    }
    // The properties stay as they are.
    false
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    // SAFETY: source is the new source; its type's type_data is ours.
    let kind = unsafe { &*sys::obs_source_get_type_data(source).cast::<TypeData>() };
    let sink = FrameSink::default();
    if kind.gpu {
        scenery::EFFECT.join();
        visualizer::EFFECT.join();
    }
    let instance = Box::new(Instance {
        raw: source,
        source: Mutex::new((kind.create)(sink.clone())),
        sink,
        gpu: kind.gpu,
        stage: visualizer::Stage::default(),
        texture: Mutex::new(Texture {
            raw: std::ptr::null_mut(),
            size: (0, 0),
        }),
    });
    let view = SettingsView {
        raw: settings,
        _life: std::marker::PhantomData,
    };
    if let Ok(mut source) = instance.source.lock() {
        source.update(&view);
    }
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once,
    // after its last render.
    let instance = unsafe { Box::from_raw(data.cast::<Instance>()) };
    if instance.gpu {
        instance.stage.clear();
        scenery::EFFECT.leave();
        visualizer::EFFECT.leave();
    }
    let raw = instance
        .texture
        .lock()
        .map_or(std::ptr::null_mut(), |t| t.raw);
    if !raw.is_null() {
        // SAFETY: the texture was made in the graphics context; destroying
        // it needs the context, which obs_enter_graphics takes.
        unsafe {
            sys::obs_enter_graphics();
            sys::gs_texture_destroy(raw);
            sys::obs_leave_graphics();
        }
    }
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared; settings is live for the call.
    let instance = unsafe { &*data.cast::<Instance>() };
    let view = SettingsView {
        raw: settings,
        _life: std::marker::PhantomData,
    };
    if let Ok(mut source) = instance.source.lock() {
        source.update(&view);
    }
}

/// Tells the instance `data` something.
///
/// # Safety
/// `data` is one of our instances, alive during the call.
unsafe fn tell(data: *mut c_void, what: impl FnOnce(&mut dyn FrameSource)) {
    // SAFETY: per the contract; it is used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    if let Ok(mut source) = instance.source.lock() {
        what(&mut **source);
    }
}

unsafe extern "C" fn activate(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { tell(data, |source| source.live(true)) };
}

unsafe extern "C" fn deactivate(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { tell(data, |source| source.live(false)) };
}

unsafe extern "C" fn show(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { tell(data, |source| source.seen(true)) };
}

unsafe extern "C" fn hide(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { tell(data, |source| source.seen(false)) };
    // SAFETY: as above.
    unsafe { &*data.cast::<Instance>() }.stage.clear();
}

unsafe extern "C" fn get_width(data: *mut c_void) -> u32 {
    // SAFETY: data is our Instance; size is atomic.
    unsafe { (*data.cast::<Instance>()).sink.size().0 }
}

unsafe extern "C" fn get_height(data: *mut c_void) -> u32 {
    // SAFETY: as in get_width.
    unsafe { (*data.cast::<Instance>()).sink.size().1 }
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut sys::gs_effect_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    if instance.gpu {
        // SAFETY: video_render runs on the graphics thread inside the
        // graphics context.
        unsafe {
            match instance.sink.painted() {
                Some(Painted::Scenery(scenery)) => scenery::draw(&scenery),
                Some(Painted::Visualizer(look)) => instance.stage.draw(&look),
                None => {}
            }
        }
        return;
    }
    let Ok(mut texture) = instance.texture.lock() else {
        return;
    };
    // SAFETY: video_render runs on the graphics thread inside the graphics
    // context; the texture is only made, changed and drawn there.
    unsafe {
        if let Some(frame) = instance.sink.take() {
            let size = (frame.width, frame.height);
            if texture.raw.is_null() || texture.size != size {
                if !texture.raw.is_null() {
                    sys::gs_texture_destroy(texture.raw);
                }
                let mut planes = [frame.rgba.as_ptr()];
                texture.raw = sys::gs_texture_create(
                    frame.width,
                    frame.height,
                    sys::GS_RGBA,
                    1,
                    planes.as_mut_ptr(),
                    sys::GS_DYNAMIC,
                );
                texture.size = size;
            } else {
                sys::gs_texture_set_image(texture.raw, frame.rgba.as_ptr(), frame.width * 4, false);
            }
        }
        if !texture.raw.is_null() {
            sys::obs_source_draw(texture.raw, 0, 0, 0, 0, false);
        }
    }
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions_of_types() {
        assert_eq!(super::versioned("text_gdiplus_v3"), ("text_gdiplus", 3));
        assert_eq!(super::versioned("onyxcast_chat"), ("onyxcast_chat", 0));
        assert_eq!(super::versioned("x_viewer"), ("x_viewer", 0));
    }
}
