//! Sources that only the recording shows (`docs/concept.md`, "Only in the
//! stream or the recording").
//!
//! The stream's picture is the main one, so a source it must not show has
//! to go from there while everything else about it stays: it is active,
//! its sound is mixed and its item keeps its place and visibility. Hiding
//! the item would end its sound, and so would libobs' `enabled` flag. A
//! filter of the app's own that draws nothing does neither. It is the
//! default for every place that shows the source; only who asks for it by
//! name sees it: a [`Context::revealed`] stand-in, which the recording's
//! scenes hold instead of the source, and views of the source by itself.
//! Forgetting one shows too little, never too much.

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::objects::{SceneItem, Source, owned_str};
use crate::{AsSource, Context, Error, ItemTurn};

/// The filter's type id. [`Context::save_sources`] leaves it out: the app
/// puts it back after a collection is loaded.
pub const WITHHELD_FILTER: &str = "onyxcast_withheld";
const REVEALED_SOURCE: &str = "onyxcast_revealed";

/// The source being drawn although it is withheld. Only used by who holds
/// the graphics context, so there is one at a time.
static REVEALED: AtomicPtr<sys::obs_source_t> = AtomicPtr::new(std::ptr::null_mut());

/// Draws `source`, also if it is withheld from the stream. What it is made
/// of (a group's sources) stays withheld.
///
/// # Safety
/// The caller holds the graphics context; `source` is live.
pub(crate) unsafe fn render_revealed(source: *mut sys::obs_source_t) {
    let outer = REVEALED.swap(source, Ordering::Relaxed);
    // SAFETY: per the contract.
    unsafe { sys::obs_source_video_render(source) };
    REVEALED.store(outer, Ordering::Relaxed);
}

/// The stand-in's `data`. What it points to is a reference each, or null
/// until it is set right after its creation.
struct StandIn {
    own: *mut sys::obs_source_t,
    /// The source it stands for, whose size it has.
    target: AtomicPtr<sys::obs_source_t>,
    /// What it draws, if not that.
    instead: AtomicPtr<sys::obs_source_t>,
    /// Draws the target also while it is withheld.
    revealed: AtomicBool,
}

impl StandIn {
    /// # Safety
    /// `data` is what [`create_stand_in`] returned, and not destroyed yet.
    unsafe fn target(data: *mut c_void) -> *mut sys::obs_source_t {
        // SAFETY: per the contract.
        unsafe { (*data.cast::<StandIn>()).target.load(Ordering::Acquire) }
    }

    /// What it draws.
    ///
    /// # Safety
    /// As [`StandIn::target`].
    unsafe fn drawn(data: *mut c_void) -> *mut sys::obs_source_t {
        // SAFETY: per the contract.
        unsafe {
            let instead = (*data.cast::<StandIn>()).instead.load(Ordering::Acquire);
            if instead.is_null() {
                StandIn::target(data)
            } else {
                instead
            }
        }
    }
}

impl Context {
    /// Registers what [`Source::set_withheld`] and [`Context::revealed`]
    /// use. Do it before a collection is loaded.
    pub fn register_withheld(&self) {
        // libobs keeps pointers to the ids: they live as long as the program.
        let id = |id: &str| Box::leak(cstring(id).into_boxed_c_str()).as_ptr();
        let hidden = sys::OBS_SOURCE_VIDEO | sys::OBS_SOURCE_SRGB | sys::OBS_SOURCE_CAP_DISABLED;
        let filter = sys::obs_source_info {
            id: id(WITHHELD_FILTER),
            type_: sys::OBS_SOURCE_TYPE_FILTER,
            output_flags: hidden,
            get_name: Some(filter_name),
            create: Some(create_filter),
            destroy: Some(destroy_filter),
            video_render: Some(render_filter),
            video_get_color_space: Some(filter_color_space),
            ..Default::default()
        };
        let stand_in = sys::obs_source_info {
            id: id(REVEALED_SOURCE),
            type_: sys::OBS_SOURCE_TYPE_INPUT,
            output_flags: hidden | sys::OBS_SOURCE_CUSTOM_DRAW,
            get_name: Some(stand_in_name),
            create: Some(create_stand_in),
            destroy: Some(destroy_stand_in),
            get_width: Some(stand_in_width),
            get_height: Some(stand_in_height),
            video_render: Some(render_stand_in),
            video_get_color_space: Some(stand_in_color_space),
            enum_active_sources: Some(enum_stand_in),
            ..Default::default()
        };
        for info in [&filter, &stand_in] {
            // SAFETY: libobs is running (`self` lives); info is valid for
            // the call and libobs copies it; the ids are leaked.
            unsafe {
                sys::obs_register_source_s(info, std::mem::size_of::<sys::obs_source_info>())
            };
        }
    }

    /// A private source that shows `source` also while it is withheld, at
    /// the same size and from the same moment. It keeps `source` alive and
    /// running.
    pub fn revealed(&self, source: &Source) -> Result<Source, Error> {
        self.stand_in(source, None, true)
    }

    /// A private source that shows `group` in another picture, at the same
    /// size, or `instead` of it a scene with that picture's own version of
    /// its members. The group itself can't be there: libobs would take its
    /// item there for the one to fit to the members.
    pub fn group_view(
        &self,
        group: &Source,
        instead: Option<&dyn AsSource>,
    ) -> Result<Source, Error> {
        self.stand_in(group, instead, false)
    }

    fn stand_in(
        &self,
        source: &Source,
        instead: Option<&dyn AsSource>,
        revealed: bool,
    ) -> Result<Source, Error> {
        let failed = || Error::CreateFailed {
            kind: "source",
            id: REVEALED_SOURCE.into(),
        };
        let target = source.new_ref().ok_or_else(failed)?;
        let stand_in =
            self.create_private_source(REVEALED_SOURCE, &source.name(), &crate::Data::new())?;
        // SAFETY: the stand-in is live and of our type, so its data is the
        // StandIn made in `create_stand_in`. Nothing shows it yet. It takes
        // references of its own, which its end releases.
        unsafe {
            let data = sys::obs_obj_get_data(stand_in.as_ptr().cast()).cast::<StandIn>();
            if data.is_null() {
                return Err(failed());
            }
            let target = sys::obs_source_get_ref(target.as_ptr());
            (*data).target.store(target, Ordering::Release);
            if let Some(instead) = instead {
                let instead = sys::obs_source_get_ref(instead.source_ptr());
                (*data).instead.store(instead, Ordering::Release);
            }
            (*data).revealed.store(revealed, Ordering::Release);
        }
        Ok(stand_in)
    }
}

impl Source {
    /// Keeps the source out of every picture but the ones that ask for it
    /// with [`Context::revealed`], from the next frame on; its sound and its
    /// place in the scenes stay. Cheap if nothing changes: call it again
    /// after filters came or moved, since this has to stay the last one, or
    /// a filter behind it would draw.
    pub fn set_withheld(&self, withheld: bool) {
        let (filter, last) = self.withheld_filter();
        match (filter, withheld) {
            (Some(filter), false) => self.remove_filter(&filter),
            (Some(filter), true) if !last => self.move_filter(&filter, crate::Order::Bottom),
            (None, true) => {
                let id = cstring(WITHHELD_FILTER);
                // SAFETY: libobs is running while sources live; the name is
                // valid for the call; the result is a new reference or null.
                let filter = Source::from_owned(unsafe {
                    sys::obs_source_create_private(id.as_ptr(), id.as_ptr(), std::ptr::null_mut())
                });
                match filter {
                    // SAFETY: both are live; libobs takes its own reference.
                    Some(filter) => unsafe {
                        sys::obs_source_filter_add(self.as_ptr(), filter.as_ptr());
                    },
                    None => log::error!("a source could not be withheld from the stream"),
                }
            }
            _ => {}
        }
    }

    pub fn is_withheld(&self) -> bool {
        self.withheld_filter().0.is_some()
    }

    /// The filter, and whether it is the last to run.
    fn withheld_filter(&self) -> (Option<Source>, bool) {
        unsafe extern "C" fn look(
            _: *mut sys::obs_source_t,
            child: *mut sys::obs_source_t,
            param: *mut c_void,
        ) {
            // SAFETY: `param` is the pair below, alive for the call; `child`
            // is a live filter lent for the callback.
            unsafe {
                let found = &mut *param.cast::<(Option<Source>, bool)>();
                if owned_str(sys::obs_source_get_id(child)) == WITHHELD_FILTER {
                    *found = (Source::from_borrowed(child), true);
                } else {
                    found.1 = false;
                }
            }
        }
        let mut found = (None, false);
        // SAFETY: the source is live; the callback only runs during the call.
        unsafe {
            sys::obs_source_enum_filters(self.as_ptr(), Some(look), (&raw mut found).cast());
        }
        found
    }

    /// A text in the source's private settings, which scene collections
    /// save and OBS passes over (see [`Source::private_flag`]). Empty when
    /// unset.
    pub fn private_text(&self, key: &str) -> String {
        let key = cstring(key);
        // SAFETY: the source is live; the settings come with a new
        // reference, which the Data wrapper releases after the text is
        // copied.
        unsafe {
            let raw = sys::obs_source_get_private_settings(self.as_ptr());
            std::ptr::NonNull::new(raw).map_or_else(String::new, |raw| {
                let data = crate::Data::from_owned(raw);
                owned_str(sys::obs_data_get_string(data.as_ptr(), key.as_ptr()))
            })
        }
    }

    pub fn set_private_text(&self, key: &str, text: &str) {
        let (key, text) = (cstring(key), cstring(text));
        // SAFETY: as in private_text; libobs keeps the change in the
        // source's own settings object.
        unsafe {
            let raw = sys::obs_source_get_private_settings(self.as_ptr());
            if let Some(raw) = std::ptr::NonNull::new(raw) {
                let data = crate::Data::from_owned(raw);
                sys::obs_data_set_string(data.as_ptr(), key.as_ptr(), text.as_ptr());
            }
        }
    }

    /// Makes this source's filters copies of `from`'s, in the same order.
    pub fn mirror_filters(&self, from: &Source) {
        for filter in self.filters() {
            self.remove_filter(&filter);
        }
        // SAFETY: both sources are live; libobs copies the filters.
        unsafe { sys::obs_source_copy_filters(self.as_ptr(), from.as_ptr()) };
    }

    /// Whether the transition runs now.
    pub fn transition_running(&self) -> bool {
        // SAFETY: the source is live (others than transitions answer no).
        unsafe { sys::obs_transition_is_active(self.as_ptr()) }
    }
}

impl SceneItem {
    /// Takes over how `from` is drawn, besides what [`SceneItem::transform`]
    /// has: the scaling filter, the blending and how it sits in its box.
    /// Cheap if nothing changes.
    pub fn copy_look(&self, from: &SceneItem) {
        let (to, from) = (self.raw(), from.raw());
        // SAFETY: both items are live.
        unsafe {
            let filter = sys::obs_sceneitem_get_scale_filter(from);
            if filter != sys::obs_sceneitem_get_scale_filter(to) {
                sys::obs_sceneitem_set_scale_filter(to, filter);
            }
            let method = sys::obs_sceneitem_get_blending_method(from);
            if method != sys::obs_sceneitem_get_blending_method(to) {
                sys::obs_sceneitem_set_blending_method(to, method);
            }
            let mode = sys::obs_sceneitem_get_blending_mode(from);
            if mode != sys::obs_sceneitem_get_blending_mode(to) {
                sys::obs_sceneitem_set_blending_mode(to, mode);
            }
            let crop = sys::obs_sceneitem_get_bounds_crop(from);
            if crop != sys::obs_sceneitem_get_bounds_crop(to) {
                sys::obs_sceneitem_set_bounds_crop(to, crop);
            }
            let align = sys::obs_sceneitem_get_bounds_alignment(from);
            if align != sys::obs_sceneitem_get_bounds_alignment(to) {
                sys::obs_sceneitem_set_bounds_alignment(to, align);
            }
        }
    }

    /// Runs the item's own transition at `turn`, if it has one, although its
    /// visibility doesn't change.
    pub fn run_turn(&self, turn: ItemTurn) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_do_transition(self.raw(), turn == ItemTurn::Show) };
    }
}

// --- The filter ---------------------------------------------------------------

unsafe extern "C" fn filter_name(_: *mut c_void) -> *const c_char {
    const NAME: &CStr = c"Only in the recording";
    NAME.as_ptr()
}

unsafe extern "C" fn create_filter(
    _: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    // All it needs to know is its own source, which outlives it.
    source.cast()
}

unsafe extern "C" fn destroy_filter(_: *mut c_void) {}

unsafe extern "C" fn render_filter(data: *mut c_void, _: *mut sys::gs_effect_t) {
    let filter = data.cast::<sys::obs_source_t>();
    // SAFETY: libobs calls this for a live filter with the graphics context
    // entered.
    unsafe {
        let parent = sys::obs_filter_get_parent(filter);
        if !parent.is_null() && REVEALED.load(Ordering::Relaxed) == parent {
            sys::obs_source_skip_video_filter(filter);
        }
    }
}

unsafe extern "C" fn filter_color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: libobs calls this for a live filter; its target is a source
    // or null, for which libobs answers sRGB.
    unsafe {
        let target = sys::obs_filter_get_target(data.cast());
        sys::obs_source_get_color_space(target, count, preferred)
    }
}

// --- The stand-in ---------------------------------------------------------------

unsafe extern "C" fn stand_in_name(_: *mut c_void) -> *const c_char {
    const NAME: &CStr = c"Only in the recording";
    NAME.as_ptr()
}

unsafe extern "C" fn create_stand_in(
    _: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    Box::into_raw(Box::new(StandIn {
        own: source,
        target: AtomicPtr::default(),
        instead: AtomicPtr::default(),
        revealed: AtomicBool::new(false),
    }))
    .cast()
}

unsafe extern "C" fn destroy_stand_in(data: *mut c_void) {
    // SAFETY: made by Box::into_raw above; libobs destroys it once. The
    // pointers are null, which libobs passes over, or our references.
    unsafe {
        let stand_in = Box::from_raw(data.cast::<StandIn>());
        sys::obs_source_release(stand_in.instead.load(Ordering::Acquire));
        sys::obs_source_release(stand_in.target.load(Ordering::Acquire));
    }
}

unsafe extern "C" fn stand_in_width(data: *mut c_void) -> u32 {
    // SAFETY: libobs calls this for a live stand-in, which holds its target.
    unsafe {
        let target = StandIn::target(data);
        if target.is_null() {
            0
        } else {
            sys::obs_source_get_width(target)
        }
    }
}

unsafe extern "C" fn stand_in_height(data: *mut c_void) -> u32 {
    // SAFETY: as in stand_in_width.
    unsafe {
        let target = StandIn::target(data);
        if target.is_null() {
            0
        } else {
            sys::obs_source_get_height(target)
        }
    }
}

unsafe extern "C" fn render_stand_in(data: *mut c_void, _: *mut sys::gs_effect_t) {
    // SAFETY: as in stand_in_width; libobs has the graphics context entered.
    unsafe {
        let drawn = StandIn::drawn(data);
        if drawn.is_null() {
            return;
        }
        if (*data.cast::<StandIn>()).revealed.load(Ordering::Acquire) {
            render_revealed(drawn);
        } else {
            sys::obs_source_video_render(drawn);
        }
    }
}

unsafe extern "C" fn stand_in_color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: as in stand_in_width.
    unsafe {
        let drawn = StandIn::drawn(data);
        if drawn.is_null() {
            sys::GS_CS_SRGB
        } else {
            sys::obs_source_get_color_space(drawn, count, preferred)
        }
    }
}

/// Passes on that the stand-in shows, so the source runs for it.
unsafe extern "C" fn enum_stand_in(
    data: *mut c_void,
    callback: sys::obs_source_enum_proc_t,
    param: *mut c_void,
) {
    // SAFETY: as in stand_in_width; the callback is libobs' own and takes a
    // live parent and child.
    unsafe {
        let drawn = StandIn::drawn(data);
        if let Some(callback) = callback
            && !drawn.is_null()
        {
            callback((*data.cast::<StandIn>()).own, drawn, param);
        }
    }
}
